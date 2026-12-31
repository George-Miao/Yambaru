"""Real per-request monitor and window consent in the offline, single-VKMS login guest."""

from configparser import ConfigParser
from contextlib import ExitStack, contextmanager, redirect_stdout
import json
import os
from pathlib import Path
import resource
from select import select
import signal
from subprocess import DEVNULL, PIPE, Popen, run
import sys
from time import monotonic

from evdev import ecodes as e

from desktop import KEYS, PID, capture, chord, desktop
from lock import inventory, native, press, wait_for
from login import CONFIG, INSTALLED, check_environment, publish_pid
from native import devices, key
from pad import open_pad
from session import DISPLAY, LOG, RUNTIME, diagnostic, pilot, scanout, start, vkms_port


PARAMS = Path("/proc/cmdline").read_text().split()
WINDOWS = "yambaru.windows=1" in PARAMS
OUTPUTS = "yambaru.switch-outputs=1" in PARAMS
if OUTPUTS:
    import cast_outputs
ROOT = RUNTIME / "cast-test"
ADVANCE = ROOT / "advance"
RECOLOR = ROOT / "recolor"
BUS = f"unix:path={RUNTIME}/bus"
BACKEND = "org.freedesktop.impl.portal.desktop.yambaru"
PORTAL = "org.freedesktop.portal.Desktop"
PATH = "/org/freedesktop/portal/desktop"
CAST = "org.freedesktop.portal.ScreenCast"
# RGB, independent of which terminal maps first in the master-stack layout.
PRIVATE = (255, 0, 255)
REVEALED = (255, 0, 128)
PUBLIC = ((255, 255, 255), (255, 128, 0), (0, 255, 0), (0, 0, 255), (0, 255, 255), (255, 255, 0))
# Alternate a midtone with green so stale samples cannot satisfy a reload.
ICC_STEPS = ("icc-on", "icc-broken", "icc-off")
BACKGROUND = (13, 18, 23)
GST_EOS = 42
PUBLIC_MISMATCH = 43
FRAME_EXPIRED = 44
# Only fixed categories cross the process boundary, never GError/debug strings.
GST_ERROR = 64
GST_SINK = 65
GST_SOURCE = 66
GST_RESOURCE = 67
GST_FORMAT = 68
GST_FLOW = 69
GST_DISCONNECTED = 70
HAS_CAPS = 8
OWNER_CHANGED = 16
RESUME_EXPIRED = 96
PLAYING = 1
PAUSED = 2
PENDING = 3
CLOSED = 4
FRONTEND_CHANGED = 8


def require_guest():
    if not (__debug__ and Path(__file__).resolve().is_relative_to("/nix/store") and
            (INSTALLED / "cast-guest").samefile(__file__) and
            "yambaru.cast-test=1" in PARAMS and not (WINDOWS and OUTPUTS) and
            Path("/run/start-yambaru").is_fifo() and
            (RUNTIME / "tty-session").stat().st_uid == 1000 and
            (cast_outputs.connectors() if OUTPUTS else vkms_port().is_file()) and
            not any(Path("/sys/class/net").glob("*/device"))):
        raise SystemExit("requires the disposable cast guest")
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def login(connector):
    assert os.getuid() == 1000 and os.ttyname(0) == "/dev/tty1"
    entry = ConfigParser(interpolation=None)
    entry.read(INSTALLED / "yambaru.desktop")
    command = entry["Desktop Entry"]["Exec"]
    assert Path(command).is_absolute()
    settings = (RUNTIME / "output.toml").read_text()
    assert connector in settings
    # Set the default before mapping, including cells exposed by chooser reflow.
    clients = [["foot", f"--app-id=cast-{name}", f"--override=colors-dark.background={bytes(rgb).hex()}",
                "--", sys.executable, __file__, "--tile", name]
               for name, rgb in (("public", PUBLIC[0]), ("private", PRIVATE))]
    if OUTPUTS:
        settings = cast_outputs.profile(settings, connector)
        clients[1][1] = "--app-id=cast-peer"
        clients[1][-1] = "peer"
    if WINDOWS:
        # The first public root owns the lowest number. Launch its peer only
        # after that map so keyboard choices do not depend on process order.
        peer = clients.pop()
        peer[1] = "--app-id=cast-peer"
        peer[-1] = "peer"
        settings += f"""
[[keyboard.extra_bindings]]
code = {e.KEY_Y}
modifiers = ["super"]
action = "spawn"
command = {json.dumps(peer)}
"""
    settings += f"""
[[keyboard.extra_bindings]]
code = {e.KEY_S}
modifiers = ["super", "ctrl", "shift"]
action = "switch-sharing"
"""
    profile = ROOT / CONFIG
    profile.parent.mkdir(parents=True)
    settings += f'''
[scene]
private_apps = ["cast-private"]
[scene.window]
inactive_dim = 0
motion.reduced = true
[desktop]
screencast = true
autostart = {json.dumps(clients)}
'''
    if OUTPUTS:
        settings += cast_outputs.rules()
    profile.write_text(settings)

    # The installed portal-enabled package must accept this exact profile offline.
    def check_config(path, expected):
        result = run(["/run/current-system/sw/bin/yambaru", "--check-config", path], env={},
                     stdin=DEVNULL, stdout=DEVNULL, stderr=PIPE, timeout=10)
        assert result.returncode == expected
        if expected:
            assert b"icc_profile" in result.stderr

    check_config(profile, 0)
    profile.with_suffix(".original").write_text(settings)
    if not (WINDOWS or OUTPUTS):
        assert 'mode = "hdr"' in settings
        profile.with_suffix(".sdr").write_text(settings.replace('mode = "hdr"', 'mode = "sdr"'))
        profile.with_suffix(".hdr").write_text(settings)
        broken = ROOT / "broken.icc"
        broken.write_bytes(b"not a monitor profile")
        for suffix, path, expected in ((".icc-on", INSTALLED / "linear-display.icc", 0),
                                       (".icc-broken", broken, 1),
                                       (".icc-missing", ROOT / "missing.icc", 1)):
            candidate = profile.with_suffix(suffix)
            candidate.write_text(settings.replace("white_nits = 203",
                                                   f"white_nits = 203\nicc_profile = {json.dumps(str(path))}"))
            check_config(candidate, expected)
        profile.with_suffix(".icc-off").write_text(settings)
        for suffix in ("", "-shot"):
            profile.with_suffix(".warm" + suffix).write_text(settings.replace(
                "white_nits = 203", "white_nits = 203\ntemperature_kelvin = 3000"))
            profile.with_suffix(".neutral" + suffix).write_text(settings)
    for suffix, ids in ((".swapped", ["cast-public", "cast-unused"]),
                        (".reordered", ["cast-unused", "cast-public"]),
                        (".repeated", ["cast-unused", "cast-public", "cast-public"])):
        profile.with_suffix(suffix).write_text(
            settings.replace('private_apps = ["cast-private"]', f'private_apps = {json.dumps(ids)}'))
    # Both rejected updates propose the original set, first while the opposite
    # set is active and again when only the startup-only setting would change.
    disabled = settings.replace("screencast = true", "screencast = false")
    profile.with_suffix(".mixed").write_text(disabled)
    profile.with_suffix(".off").write_text(disabled)
    # Leave the login locked at teardown. No password, PAM helper or unlock.
    publish_pid(os.getpid())
    os.execve(command, [command], dict(os.environ, XDG_CONFIG_HOME=str(ROOT),
                                      DBUS_SESSION_BUS_ADDRESS=BUS))


def tile(name):
    assert os.getuid() == 1000 and os.ttyname(0).startswith("/dev/pts/")
    assert os.environ["WAYLAND_DISPLAY"] == DISPLAY and "WAYLAND_SOCKET" not in os.environ

    def fill(rgb):
        # Change the default too, not just the cells in the current grid.
        os.write(1, f"\033[?25l\033]11;#{bytes(rgb).hex()}\033\\\033[49m\033[2J".encode())

    if name in ("peer", "private"):
        fill(PRIVATE)
        os.mkfifo(RECOLOR, 0o600)
        with RECOLOR.open("rb", buffering=0) as updates:
            if name == "peer":
                assert updates.read(1) == b"x"
                RECOLOR.unlink()
                return
            assert updates.read(1) == b"+"
            fill(REVEALED)
    else:
        fill(PUBLIC[0])
        os.mkfifo(ADVANCE, 0o600)
        with ADVANCE.open("rb", buffering=0) as updates:
            # The window workflow keeps this terminal open after the
            # receiver exits. Only monitor sharing drives the lock cycle.
            colors = PUBLIC[1:2] if WINDOWS else PUBLIC[1:]
            if not (WINDOWS or OUTPUTS):
                colors = PUBLIC[1:3] * (2 + len(ICC_STEPS)) + PUBLIC[3:]
            for color in colors:
                assert updates.read(1) == b"+"
                fill(color)
            if not WINDOWS:
                assert updates.read(1) == b"+"
                fill((255, 0, 0))
                (ROOT / "changed-under-cover").touch()
    signal.pause()


def query(bus, method, name):
    # Also used by the GTK-only portal guest. Its root controller has no GI.
    from gi.repository import Gio, GLib
    return bus.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                         method, GLib.Variant("(s)", (name,)), None,
                         Gio.DBusCallFlags.NO_AUTO_START, 3000, None).unpack()[0]


def owner(bus, name):
    from gi.repository import Gio, GLib
    try:
        return query(bus, "GetNameOwner", name)
    except GLib.Error as error:
        if Gio.DBusError.get_remote_error(error) == "org.freedesktop.DBus.Error.NameHasNoOwner":
            return None
        raise


def launched(bus, name):
    # Do not trigger service activation. Both the private broker and the
    # official frontend must already belong to the installed desktop login.
    unique = wait_for(lambda: owner(bus, name))
    process = Path("/proc") / str(query(bus, "GetConnectionUnixProcessID", unique))
    assert process.stat().st_uid == 1000
    assert (process / "exe").readlink().is_relative_to("/nix/store")
    assert f"PPid:\t{PID.read_text()}" in (process / "status").read_text().splitlines()
    return unique


def reload_profile(suffix, *, rejection=None):
    daemon = os.pidfd_open(int(PID.read_text()))
    try:
        offset = LOG.stat().st_size
        profile = ROOT / CONFIG
        profile.with_suffix(suffix).replace(profile)
        signal.pidfd_send_signal(daemon, signal.SIGHUP)
        line = diagnostic(offset, "yambaru: config reload ")
        if rejection is None:
            assert "yambaru: config reload accepted" in line
        else:
            assert "yambaru: config reload rejected:" in line and rejection in line
    finally:
        os.close(daemon)


@contextmanager
def listen(bus, interface, name, path):
    loop = GLib.MainLoop()
    replies = []

    def response(connection, sender, path, interface, signal, values, *unused):
        replies.append(values)
        loop.quit()

    def receive(*, poll=False):
        if poll:
            # Dispatch queued signals only. Absence here is not proof of liveness.
            loop.get_context().iteration(False)
            return bool(replies)
        # The other signal's loop may already have dispatched this one.
        if not replies:
            timeout = GLib.timeout_source_new(8000)
            timeout.set_callback(lambda *_: loop.quit())
            timeout.attach(loop.get_context())
            try:
                loop.run()
            finally:
                timeout.destroy()
        assert len(replies) == 1
        return replies[0].unpack()

    subscription = bus.signal_subscribe(PORTAL, interface, name, path, None,
                                        Gio.DBusSignalFlags.NONE, response)
    try:
        yield receive
    finally:
        bus.signal_unsubscribe(subscription)


def request(bus, method, token, signature, *args, dispatched=None, **options):
    # Subscribe to this exact request before calling: even a synchronous denial
    # can reply before the caller receives its request object path.
    sender = bus.get_unique_name()[1:].replace(".", "_")
    path = f"{PATH}/request/{sender}/{token}"
    with listen(bus, "org.freedesktop.portal.Request", "Response", path) as receive:
        options["handle_token"] = GLib.Variant("s", token)
        payload = GLib.Variant(f"({signature}a{{sv}})", (*args, options))
        reply = bus.call_sync(PORTAL, PATH, CAST, method, payload, None,
                              Gio.DBusCallFlags.NO_AUTO_START, 8000, None)
        assert reply.unpack() == (path,)
        if dispatched:
            dispatched(receive)
        return receive()


def remote(bus, session):
    response, fds = bus.call_with_unix_fd_list_sync(
        PORTAL, PATH, CAST, "OpenPipeWireRemote", GLib.Variant("(oa{sv})", (session, {})),
        GLib.VariantType.new("(h)"), Gio.DBusCallFlags.NO_AUTO_START, 5000, None, None)
    return fds.get(response.unpack()[0])


def denied(bus, session):
    try:
        fd = remote(bus, session)
    except GLib.Error as error:
        assert Gio.DBusError.get_remote_error(error) == "org.freedesktop.DBus.Error.AccessDenied"
    else:
        os.close(fd)
        raise AssertionError("unauthorized session yielded a remote")
    print("denied", flush=True)


def create(bus, attempt):
    code, result = request(bus, "CreateSession", f"create_{attempt}", "",
                           session_handle_token=GLib.Variant("s", f"session_{attempt}"))
    assert code == 0
    return result["session_handle"]


def choose(bus, attempt, *, policy=None, types=1):
    interrupt = policy in ("swapped", "withdraw")
    session = create(bus, attempt)

    def while_open(receive):
        if policy == "withdraw":
            assert input() == "withdraw"
            remove_peer()
            return
        # Wait for the keyboard driver to confirm the monitor is selected, but
        # not yet approved. Only the ordinary pilot owns and reloads the file.
        if policy != "unselected":
            assert input() == "reload"
            reload_profile(f".{policy}")
            print(policy, flush=True)
        if policy in ("reordered", "unselected"):
            assert input() == "check"
            # Order the last observation before Share after any Response the
            # frontend has already sent, even if its chooser is still visible.
            bus.call_sync(PORTAL, PATH, "org.freedesktop.DBus.Peer", "Ping", None,
                          GLib.VariantType.new("()"), Gio.DBusCallFlags.NO_AUTO_START, 5000, None)
            assert not receive(poll=True)
            print("pending", flush=True)

    def select_sources():
        print("prompt", flush=True)
        return request(bus, "SelectSources", f"select_{attempt}", "o", session,
                       dispatched=while_open if policy else None,
                       types=GLib.Variant("u", types), cursor_mode=GLib.Variant("u", 1),
                       multiple=GLib.Variant("b", False))

    if attempt in (0, "maximized", "fullscreen") or interrupt:
        # The public portal replies before it closes the cancelled session.
        # A merely unstarted session can also lack streams; require closure.
        with listen(bus, "org.freedesktop.portal.Session", "Closed", session) as closed:
            code, result = select_sources()
            print("select-returned", flush=True)
            # The broker can explicitly cancel before exit (1), or disappear
            # before replying, which the frontend reports as unavailable (2).
            if interrupt and code == 2:
                assert not result
            else:
                assert code == 1 and not result
            print("interrupted" if interrupt else "cancelled", flush=True)
            closed()
        print("closed", flush=True)
        denied(bus, session)
        assert input() == "dismissed"
        return
    code, result = select_sources()
    assert code == 0
    print("selected", flush=True)
    assert input() == "dismissed"
    return session


def start_stream(bus, session, attempt, *, kind=1):
    code, result = request(bus, "Start", f"start_{attempt}", "os", session, "")
    print("start-reply", flush=True)
    assert code == 0
    print("authorized", flush=True)
    assert "restore_token" not in result
    print("transient", flush=True)
    (node, properties), = result["streams"]
    print("single-stream", flush=True)
    assert properties["source_type"] == kind
    assert not {"mapping_id", "title", "app_id", "identifier"} & properties.keys()
    print("monitor" if kind == 1 else "window", flush=True)
    return node


def media_error(message, sink):
    if message.src == sink:
        return GST_SINK
    if not isinstance(message.src, Gst.Element) or (
            message.src.get_factory() != Gst.ElementFactory.find("pipewiresrc")):
        return GST_ERROR
    details = message.get_structure()
    if details is None or not details.has_field("gerror"):
        return GST_SOURCE
    try:
        error = details.get_value("gerror")
    except TypeError:  # GI cannot unbox this field.
        return GST_SOURCE
    if not isinstance(error, GLib.Error):
        return GST_SOURCE
    if error.matches(Gst.ResourceError.quark(), Gst.ResourceError.NOT_FOUND):
        return GST_DISCONNECTED
    if error.matches(Gst.ResourceError.quark(), Gst.ResourceError.FAILED):
        return GST_RESOURCE
    if error.matches(Gst.StreamError.quark(), Gst.StreamError.FORMAT):
        return GST_FORMAT
    if error.matches(Gst.StreamError.quark(), Gst.StreamError.FAILED):
        return GST_FLOW
    return GST_SOURCE


class FrameTimeout(TimeoutError):
    pass


class Stream:
    def __init__(self, resources, bus, session, node, backend, *, report_disconnect=False):
        # No default PipeWire connection. Keep the original consumer running
        # through the next approval to catch reconnection or node ID reuse.
        fd = remote(bus, session)
        resources.callback(os.close, fd)
        print("remote", flush=True)
        disconnect = " on-disconnect=error" if report_disconnect else ""
        pipeline = Gst.parse_launch(
            f"pipewiresrc fd={fd} path={node}{disconnect} ! video/x-raw,format=BGRx,width=1280,height=720 "
            "! appsink name=frames sync=false max-buffers=2 drop=false enable-last-sample=false")
        resources.callback(pipeline.set_state, Gst.State.NULL)
        self.pipeline = pipeline
        self.sink = pipeline.get_by_name("frames")
        self.bus = pipeline.get_bus()
        self.control = bus
        self.backend = backend
        self.mask = None
        print("pipeline", flush=True)
        assert pipeline.set_state(Gst.State.PLAYING) != Gst.StateChangeReturn.FAILURE
        print("play-requested", flush=True)

    def require_state(self, state):
        result, current, pending = self.pipeline.get_state(5 * Gst.SECOND)
        assert result in (Gst.StateChangeReturn.SUCCESS, Gst.StateChangeReturn.NO_PREROLL)
        assert current == state and pending == Gst.State.VOID_PENDING

    def sample(self, timeout=0, *, announce=False):
        sample = self.sink.emit("try-pull-sample", timeout)
        if sample is None:
            return None
        if announce:
            print("sample", flush=True)
            caps = sample.get_caps()
            assert caps.is_fixed() and caps.get_size() == 1
            video = caps.get_structure(0)
            assert video.get_name() == "video/x-raw" and video.get_string("format") == "BGRx"
            assert video.get_int("width") == (True, 1280) and video.get_int("height") == (True, 720)
            print("negotiated", flush=True)
        data = sample.get_buffer()
        assert data.get_size() == 1280 * 720 * 4
        if announce:
            print("sized", flush=True)
        # Interior of both columns, away from decorations, cursor and labels.
        return tuple(bytes(data.extract_dup(4 * (1280 * y + x), 3))[::-1]
                     for x in (320, 960) for y in (240, 480))

    def pause(self):
        self.require_state(Gst.State.PLAYING)
        assert self.pipeline.set_state(Gst.State.PAUSED) != Gst.StateChangeReturn.FAILURE
        self.require_state(Gst.State.PAUSED)
        print("paused", flush=True)

    def blank(self, previous, *, paused=False):
        # Samples already copied into the two appsink slots are outside
        # the compositor's control. A black frame must follow, not a stall.
        assert input() == "switch"
        if paused:
            # Remain paused until the suspended grant has actually closed.
            self.require_state(Gst.State.PAUSED)
            assert self.pipeline.set_state(Gst.State.PLAYING) != Gst.StateChangeReturn.FAILURE
        for queued in range(3):
            pixels = self.sample(5 * Gst.SECOND)
            assert pixels is not None
            if not any(any(pixel) for pixel in pixels):
                break
            assert queued < 2 and pixels == previous
        self.mask = None
        print("blank", flush=True)
        assert input() == "check"
        # A second shortcut and confirming without selecting a row must
        # produce neither old nor new content, nor revoke the receiver.
        pixels = self.sample(250 * Gst.MSECOND)
        assert pixels is None or not any(any(pixel) for pixel in pixels)
        self.require_state(Gst.State.PLAYING)
        assert not self.bus.pop_filtered(Gst.MessageType.ERROR | Gst.MessageType.EOS)
        assert owner(self.control, BACKEND) == self.backend
        print("pending", flush=True)

    def displayed(self, color):
        public, mask = self.mask
        return tuple(bytes(color) if i in (public, public + 1) else mask for i in range(4))

    def expect(self, color, previous=None):
        # Announce only the first delivery, never each pending frame while
        # waiting for the new color. No media, caps or error messages leave here.
        announce = True

        def matches():
            nonlocal announce
            message = self.bus.pop_filtered(Gst.MessageType.ERROR | Gst.MessageType.EOS)
            if message is not None:
                if message.type == Gst.MessageType.EOS:
                    raise SystemExit(GST_EOS)
                failure = media_error(message, self.sink)
                if self.sink.get_static_pad("sink").has_current_caps():
                    failure |= HAS_CAPS
                if owner(self.control, BACKEND) != self.backend:
                    failure |= OWNER_CHANGED
                raise SystemExit(failure)
            pixels = self.sample(100 * Gst.MSECOND, announce=announce)
            if not pixels:
                return False
            left, right = pixels[:2], pixels[2:]
            assert left[0] == left[1] and right[0] == right[1]
            if announce:
                print("paired", flush=True)
            # Determine the mapping once. Every sample, including one still
            # carrying the last public color, must have the same dark mask.
            public = 0 if max(left[0]) == 255 else 2
            other = pixels[2 - public]
            assert all(abs(a - b) <= 1 for a, b in zip(other, BACKGROUND, strict=True))
            mask = public, other
            assert self.mask is None or self.mask == mask
            self.mask = mask
            if announce:
                print("masked", flush=True)
                announce = False
            if previous and pixels[public] == bytes(previous):
                return False
            if pixels[public] != bytes(color):
                raise SystemExit(PUBLIC_MISMATCH)
            print("public", flush=True)
            return True

        try:
            wait_for(matches)
        except TimeoutError as error:
            raise FrameTimeout from error

    def disconnected(self, color):
        message = self.bus.timed_pop_filtered(8 * Gst.SECOND, Gst.MessageType.ERROR)
        assert message is not None
        assert media_error(message, self.sink) in (GST_DISCONNECTED, GST_RESOURCE)
        self.revoked(color)
        print("disconnected", flush=True)

    def revoked(self, queued=None):
        # The two non-dropping appsink slots can predate the stop chord. Never
        # allow another colored sample once that queue has been drained.
        for index in range(3):
            pixels = self.sample()
            if pixels is None:
                return
            if not any(any(pixel) for pixel in pixels):
                queued = None
                continue
            assert queued is not None and index < 2
            public, mask = self.mask
            assert pixels[public:public + 2] == (bytes(queued),) * 2
            assert pixels[2 - public:4 - public] == (mask,) * 2


def under_cover(bus, paint):
    # A lost PipeWire link need not post EOS. Observe the name through the
    # first backoff interval while the non-dropping sinks retain any delivery.
    changes = []
    subscription = bus.signal_subscribe(
        "org.freedesktop.DBus", "org.freedesktop.DBus", "NameOwnerChanged",
        "/org/freedesktop/DBus", BACKEND, Gio.DBusSignalFlags.NONE, lambda *_: changes.append(True))
    try:
        assert owner(bus, BACKEND) is None
        paint.write(b"+")
        wait_for((ROOT / "changed-under-cover").exists)
        loop = GLib.MainLoop()
        GLib.timeout_add(1000, loop.quit)
        loop.run()
        assert not changes and owner(bus, BACKEND) is None
    finally:
        bus.signal_unsubscribe(subscription)


def detach(bus, backend, frontend, paint):
    session = choose(bus, 1)
    with listen(bus, "org.freedesktop.portal.Session", "Closed", session) as closed, ExitStack() as resources:
        node = start_stream(bus, session, 1)
        stream = Stream(resources, bus, session, node, backend)
        stream.expect(PUBLIC[0])
        stream.pause()

        # The session belongs to the original sender even while paused.
        # A fresh connection must be denied before it obtains a remote.
        flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
        other = Gio.DBusConnection.new_for_address_sync(BUS, flags, None, None)
        try:
            assert other.get_unique_name() and other.get_unique_name() != bus.get_unique_name()
            denied(other, session)
        finally:
            other.close_sync(None)
        stream.require_state(Gst.State.PAUSED)

        # This color did not exist before resumption. Queued pre-pause frames
        # cannot satisfy the second witness on the original pipeline.
        assert stream.pipeline.set_state(Gst.State.PLAYING) != Gst.StateChangeReturn.FAILURE
        paint.write(b"+")
        print("updated", flush=True)
        try:
            stream.expect(PUBLIC[1], previous=PUBLIC[0])
        except FrameTimeout:
            # Only inspect state once the existing delivery deadline has expired.
            result, current, pending = stream.pipeline.get_state(0)
            failure = RESUME_EXPIRED
            if result == Gst.StateChangeReturn.ASYNC:
                failure |= PENDING
            elif result != Gst.StateChangeReturn.FAILURE and pending == Gst.State.VOID_PENDING:
                if current == Gst.State.PLAYING:
                    failure |= PLAYING
                elif current == Gst.State.PAUSED:
                    failure |= PAUSED
            if closed(poll=True):
                failure |= CLOSED
            if owner(bus, PORTAL) != frontend:
                failure |= FRONTEND_CHANGED
            if owner(bus, BACKEND) != backend:
                failure |= OWNER_CHANGED
            raise SystemExit(failure) from None
        stream.require_state(Gst.State.PLAYING)
        print("resumed", flush=True)
        assert owner(bus, BACKEND) == backend and owner(bus, PORTAL) == frontend
        print("owners", flush=True)

        # NULL destroys pipewiresrc's stream, not our caller or original fd.
        # Require the portal to retire the grant without a Session.Close call.
        assert stream.pipeline.set_state(Gst.State.NULL) == Gst.StateChangeReturn.SUCCESS
        stream.require_state(Gst.State.NULL)
        print("detached", flush=True)
        closed()
        print("closed", flush=True)
        denied(bus, session)
        assert owner(bus, BACKEND) == backend and owner(bus, PORTAL) == frontend
        print("owners", flush=True)
        return stream.mask[0]


def replacement(bus, backend, frontend):
    wait_for(lambda: owner(bus, BACKEND) != backend)
    current = launched(bus, BACKEND)
    assert current != backend and owner(bus, PORTAL) == frontend
    print("replaced", flush=True)
    return current


def privacy(resources, bus, backend, frontend, original):
    choose(bus, "pending", policy="swapped")
    backend = replacement(bus, backend, frontend)

    # A fresh grant must show the opposite tile without remapping either root.
    session = choose(bus, "privacy", policy="reordered")
    node = start_stream(bus, session, "privacy")
    stream = Stream(resources, bus, session, node, backend, report_disconnect=True)
    stream.expect(PRIVATE)
    assert stream.mask[0] != original
    # Equivalent policy changes must keep this very receiver authorized.
    # The next color is drawn after both reloads, never a pre-reload sample.
    reload_profile(".repeated")
    print("repeated", flush=True)
    reload_profile(".mixed", rejection="changing desktop.screencast requires restart")
    print("reload-rejected", flush=True)
    with RECOLOR.open("wb", buffering=0) as paint:
        paint.write(b"+")
    print("updated", flush=True)
    stream.expect(REVEALED, previous=PRIVATE)
    assert owner(bus, BACKEND) == backend and owner(bus, PORTAL) == frontend
    print("owners", flush=True)

    # Restore the original set while this same receiver is still consuming.
    # Require a real link withdrawal, not just a period with no new samples.
    reload_profile(".original")
    print("restored", flush=True)
    backend = replacement(bus, backend, frontend)
    stream.disconnected(REVEALED)
    return backend, stream


def remove_peer():
    with RECOLOR.open("wb", buffering=0) as stop:
        stop.write(b"x")
    print("withdraw", flush=True)


def window_requests(bus, backend, frontend):
    # Window capture never embeds a cursor. A window-only caller requesting
    # it must not be silently offered a monitor instead.
    session = create(bus, "embedded")
    with listen(bus, "org.freedesktop.portal.Session", "Closed", session) as closed:
        code, reply = request(bus, "SelectSources", "embedded", "o", session,
                              types=GLib.Variant("u", 2), cursor_mode=GLib.Variant("u", 2))
        assert code in (1, 2) and not reply
        closed()
    denied(bus, session)
    choose(bus, 0, types=2, policy="unselected")
    session = choose(bus, "solo", types=2)
    with ExitStack() as resources:
        node = start_stream(bus, session, "solo", kind=2)
        stream = Stream(resources, bus, session, node, backend)
        pixels = stream.sample(8 * Gst.SECOND, announce=True)
        assert pixels == (bytes(PUBLIC[0]),) * 4
        print("monocle", flush=True)
        assert input() == "stop"
        backend = replacement(bus, backend, frontend)
    assert input() == "pair"

    for expansion in ("maximized", "fullscreen"):
        assert input() == "expanded"
        choose(bus, expansion, types=2)

    # Closing a candidate invalidates an outstanding snapshot. Closing the
    # approved window before Start must invalidate the session as well.
    assert input() == "restored"
    choose(bus, "lost", types=2, policy="withdraw")
    assert input() == "pair"
    session = choose(bus, "before_start", types=2)
    with listen(bus, "org.freedesktop.portal.Session", "Closed", session) as closed:
        remove_peer()
        closed()
    denied(bus, session)
    assert input() == "pair"

    # Both tiles are public. Only the holder of the selected handle may
    # change the received pixels, including after an entirely new approval.
    with ExitStack() as resources, ADVANCE.open("wb", buffering=0) as paint:
        session = choose(bus, "mixed", types=3)
        node = start_stream(bus, session, "mixed", kind=2)
        first = Stream(resources, bus, session, node, backend, report_disconnect=True)
        first.expect(PUBLIC[0])
        paint.write(b"+")
        first.expect(PUBLIC[1], previous=PUBLIC[0])
        original = first.mask[0]
        print("mixed", flush=True)
        with listen(bus, "org.freedesktop.portal.Session", "Closed", session) as closed:
            first.blank(first.displayed(PUBLIC[1]))
            assert input() == "approved"
            first.expect(PRIVATE)
            assert first.mask[0] != original
            assert owner(bus, PORTAL) == frontend
            print("switched", flush=True)
            first.pause()
            first.blank(first.displayed(PRIVATE), paused=True)
            assert input() == "cancelled"
            closed()
        denied(bus, session)
        first.disconnected(None)
        assert owner(bus, BACKEND) == backend and owner(bus, PORTAL) == frontend

        session = choose(bus, "second", types=2)
        with listen(bus, "org.freedesktop.portal.Session", "Closed", session) as closed:
            node = start_stream(bus, session, "second", kind=2)
            last = Stream(resources, bus, session, node, backend, report_disconnect=True)
            last.expect(PRIVATE)
            assert original != last.mask[0]
            first.revoked()
            remove_peer()
            closed()
        denied(bus, session)
        last.disconnected(PRIVATE)
        first.revoked()
        assert owner(bus, PORTAL) == frontend
        print("quiet", flush=True)


def output_requests(bus, backend, frontend):
    with ExitStack() as resources:
        session = choose(bus, "output")
        node = start_stream(bus, session, "output")
        stream = Stream(resources, bus, session, node, backend, report_disconnect=True)
        # The portal's output order need not match the kernel's connectors.
        # Each head has a single half-width scrolling tile. The other
        # column must show only the dark background, never the other head.
        def monitor():
            pixels = stream.sample(8 * Gst.SECOND, announce=True)
            assert pixels and pixels[0] == pixels[1] and pixels[2] == pixels[3]
            assert pixels[0] in (bytes(PUBLIC[0]), bytes(PRIVATE))
            assert all(abs(a - b) <= 1 for a, b in zip(pixels[2], BACKGROUND, strict=True))
            return pixels

        first = monitor()
        print("output", flush=True)
        stream.blank(first)
        assert input() == "approved"
        second = monitor()
        assert second[0] != first[0]
        assert owner(bus, BACKEND) == backend and owner(bus, PORTAL) == frontend
        print("switched", flush=True)
        stream.blank(second)
        assert input() == "stop"
        replacement(bus, backend, frontend)
        stream.disconnected(None)
        denied(bus, session)


def calibrated_stream(stream, paint):
    def patch(color, previous):
        assert input() == "paint"
        paint.write(b"+")
        stream.expect(color, previous=previous)

    orange, green = PUBLIC[1:3]
    patch(orange, green)
    for preset in ICC_STEPS:
        assert input() == preset
        reload_profile("." + preset, rejection="icc_profile" if preset == "icc-broken" else None)
        print(preset, flush=True)
        # Require both patches again from this very node after each decision.
        patch(green, orange)
        patch(orange, green)
    patch(green, orange)


def consume():
    assert os.getuid() == os.geteuid() == 1000 and os.environ["DBUS_SESSION_BUS_ADDRESS"] == BUS
    signal.alarm(70)
    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    backend = launched(bus, BACKEND)
    frontend = launched(bus, PORTAL)
    interfaces, = bus.call_sync(PORTAL, PATH, "org.freedesktop.DBus.Introspectable", "Introspect",
                                None, None, Gio.DBusCallFlags.NO_AUTO_START, 3000, None).unpack()
    assert 'interface name="org.freedesktop.portal.GlobalShortcuts"' not in interfaces
    source_types = bus.call_sync(PORTAL, PATH, "org.freedesktop.DBus.Properties", "Get",
                                 GLib.Variant("(ss)", (CAST, "AvailableSourceTypes")), None,
                                 Gio.DBusCallFlags.NO_AUTO_START, 8000, None)
    assert source_types.unpack() == (3,)
    if OUTPUTS:
        output_requests(bus, backend, frontend)
        return
    if WINDOWS:
        window_requests(bus, backend, frontend)
        return
    choose(bus, 0)
    with ExitStack() as resources, ADVANCE.open("wb", buffering=0) as paint:
        original = detach(bus, backend, frontend, paint)
        backend, retired = privacy(resources, bus, backend, frontend, original)
        # VKMS stays SDR in both modes. Check actual Closed/AccessDenied
        # and a dead PipeWire node here. The held-primary test independently
        # checks grant invalidation before dispatching a replacement.
        session = choose(bus, "signal")
        with listen(bus, "org.freedesktop.portal.Session", "Closed", session) as closed:
            node = start_stream(bus, session, "signal")
            changed = Stream(resources, bus, session, node, backend, report_disconnect=True)
            changed.expect(PUBLIC[1])
            assert input() == "sdr"
            reload_profile(".sdr")
            print("sdr", flush=True)
            closed()
        denied(bus, session)
        backend = replacement(bus, backend, frontend)
        changed.disconnected(PUBLIC[1])
        assert input() == "hdr"
        reload_profile(".hdr")
        print("hdr", flush=True)
        backend = replacement(bus, backend, frontend)
        paint.write(b"+")
        previous = None
        for attempt, action in ((2, "stop"), (3, "lock")):
            session = choose(bus, attempt)
            closed = resources.enter_context(listen(bus, "org.freedesktop.portal.Session", "Closed", session))
            node = start_stream(bus, session, attempt)
            stream = Stream(resources, bus, session, node, backend)
            first, second = PUBLIC[2 * attempt - 2:2 * attempt]
            stream.expect(first)
            changed.revoked()
            assert stream.mask[0] == original
            retired.revoked()
            if previous:
                previous.revoked()
                print("retired", flush=True)
            else:
                reload_profile(".off", rejection="changing desktop.screencast requires restart")
                print("reload-rejected", flush=True)
                calibrated_stream(stream, paint)
                assert input() == "warm"
                reload_profile(".warm")
                print("warm", flush=True)
                assert input() == "displayed"
            paint.write(b"+")
            print("updated", flush=True)
            stream.expect(second, previous=first)
            assert owner(bus, BACKEND) == backend and owner(bus, PORTAL) == frontend
            print("owners", flush=True)
            retired.revoked()
            if previous:
                previous.revoked()
            else:
                # This same receiver saw full blue, not the warmed display.
                assert input() == "neutral"
                reload_profile(".neutral")
                print("neutral", flush=True)
                assert input() == "displayed"
                stream.require_state(Gst.State.PLAYING)
            print("live", flush=True)
            assert input() == action
            wait_for(lambda: owner(bus, BACKEND) != backend)
            # Disappearance of the PipeWire node alone can leave an idle
            # browser track alive. The caller must also lose the XDP session.
            closed()
            denied(bus, session)
            print("withdrawn", flush=True)
            stream.revoked(second)
            print("drained", flush=True)
            if action == "stop":
                # Local capture and a grant are mutually exclusive. Keep
                # the blue patch stationary until the screenshot is saved.
                for preset in ("warm-shot", "neutral-shot"):
                    assert input() == preset
                    reload_profile("." + preset)
                    print(preset, flush=True)
                    assert input() == "displayed"
                paint.write(b"+")
                successor = launched(bus, BACKEND)
                assert successor != backend
                backend = successor
                previous = stream
                print("replaced", flush=True)
            else:
                assert input() == "covered"
                under_cover(bus, paint)
                print("absent", flush=True)
                stream.revoked()
                previous.revoked()
                retired.revoked()
                print("quiet", flush=True)


def shown(count, layout="master-stack", *, hidden=0, dialog=False):
    state = inventory()["state"]
    head, = state["outputs"]
    view = head["displayed"]
    if not view or view["overview"] or view["layout"] != layout:
        return None
    workspace, = [w for w in head["workspaces"] if w["key"] == view["workspace"]]
    if len(workspace["placements"]) != count + hidden:
        return None
    placements = [p for p in workspace["placements"] if p["displayed"]]
    if len(placements) == count and all(p["controller"] for p in placements):
        focused = [p["window"] for p in placements if p["focused"]]
        if focused:
            assert len(focused) == 1 and state["keyboard"] == head["key"]
            pinned = [p["window"] for p in placements if p.get("always_on_top")]
            if pinned != (focused if dialog else []):
                return None
            return [p["window"] for p in placements], focused[0]


def locked(before):
    # This login ends under cover with two tiles still running, not a PAM
    # round trip. Confirm the physical cover and keep its revision as a fence.
    state = native()
    if state.get("lock") != "ready":
        return None
    head, = state["outputs"]
    assert state.get("keyboard") is None
    assert head["presented_frame"] is None and head.get("workspace") is None
    event = inventory()
    assert event["epoch"] == before["epoch"] and event["revision"] > before["revision"]
    assert event["state"] == {"outputs": [], "keyboard": None}
    return event["revision"]


def workflow(keyboard, consumer, tiles, layout):
    # Separate call sites let the guest report the first failed contract by
    # traceback coordinates alone. No error/status payload is logged.
    def fail_media(kind):
        assert kind != GST_SINK
        assert kind != GST_SOURCE
        assert kind != GST_RESOURCE
        assert kind != GST_FORMAT
        assert kind != GST_FLOW
        assert kind != GST_DISCONNECTED
        raise AssertionError("pipeline error")

    def fail_delivery(status):
        if status & HAS_CAPS:
            fail_media(status ^ HAS_CAPS)
        fail_media(status)

    def fail_resume(status):
        assert status != PLAYING
        assert status != PAUSED
        assert status != PENDING
        raise AssertionError("no settled playback state at delivery deadline")

    def fail_session(status):
        if status & CLOSED:
            fail_resume(status ^ CLOSED)
        fail_resume(status)

    def fail_frontend(status):
        if status & FRONTEND_CHANGED:
            fail_session(status ^ FRONTEND_CHANGED)
        fail_session(status)

    def expect(event):
        # Read only this token. Adjacent flushes can arrive together, and
        # readiness of a pipe does not guarantee a complete line.
        deadline = monotonic() + 12
        expected = event + b"\n"
        offset = 0
        while offset < len(expected):
            remaining = deadline - monotonic()
            assert remaining > 0 and select([consumer.stdout], [], [], remaining)[0]
            chunk = os.read(consumer.stdout.fileno(), len(expected) - offset)
            if not chunk:
                status = consumer.wait(timeout=2)
                assert status != GST_EOS
                assert status != PUBLIC_MISMATCH
                assert status != FRAME_EXPIRED
                if GST_ERROR <= status < GST_ERROR + 32:
                    if status & OWNER_CHANGED:
                        fail_delivery(status ^ OWNER_CHANGED)
                    fail_delivery(status)
                if RESUME_EXPIRED <= status < RESUME_EXPIRED + 32:
                    reason = status - RESUME_EXPIRED
                    if reason & OWNER_CHANGED:
                        fail_frontend(reason ^ OWNER_CHANGED)
                    fail_frontend(reason)
                raise AssertionError("consumer exited before checkpoint")
            assert expected.startswith(chunk, offset)
            offset += len(chunk)

    def frame_received():
        expect(b"sample")
        expect(b"negotiated")
        expect(b"sized")
        expect(b"paired")
        expect(b"masked")
        expect(b"public")

    def first_frame(kind=b"monitor", *, full=False):
        expect(b"start-reply")
        expect(b"authorized")
        expect(b"transient")
        expect(b"single-stream")
        expect(kind)
        expect(b"remote")
        expect(b"pipeline")
        expect(b"play-requested")
        if full:
            expect(b"sample")
            expect(b"negotiated")
            expect(b"sized")
            expect(b"output" if OUTPUTS else b"monocle")
        else:
            frame_received()

    def calibration():
        original, = native()["outputs"]
        signal = original["signal"]
        assert signal["settled"] and signal["presented"] == "sdr" and signal["format"] == "XR24"
        assert signal["requested"] == "hdr" and signal["fallback_reason"] == "edid"
        assert original["icc_configured"] is False

        def head():
            current, = native()["outputs"]
            assert current["generation"] == original["generation"] and current["signal"] == signal
            assert current["temperature_kelvin"] == original["temperature_kelvin"]
            return current

        def changed(frame, before, configured):
            def presented():
                current = head()
                assert current["icc_configured"] is configured
                if current["presented_frame"] > frame:
                    crc = scanout()
                    if crc != before:
                        return crc

            return wait_for(presented)

        def paint(before, configured):
            frame = head()["presented_frame"]
            consumer.stdin.write(b"paint\n")
            frame_received()
            return changed(frame, before, configured)

        baseline = paint(scanout(), False)
        active = None
        for preset in ICC_STEPS:
            frame = head()["presented_frame"]
            consumer.stdin.write(preset.encode() + b"\n")
            expect(preset.encode())
            configured = preset != "icc-off"
            # No client damage until the stationary patch has really flipped.
            if preset == "icc-on":
                active = changed(frame, baseline, True)
            elif preset == "icc-off":
                assert changed(frame, active, False) == baseline
            else:
                assert head()["icc_configured"] is True and scanout() == active
            # A rejected update need not schedule a flip. Repaint to prove
            # the next frame still uses the old transform, not just old pixels.
            expected = active if configured else baseline
            green = paint(expected, configured)
            assert paint(green, configured) == expected
        paint(baseline, False)

    def retint(command, kelvin):
        head, = native()["outputs"]
        before = scanout()
        consumer.stdin.write(command + b"\n")
        expect(command)

        def changed():
            current, = native()["outputs"]
            assert current["generation"] == head["generation"] and current["signal"] == head["signal"]
            return (current["temperature_kelvin"] == kelvin and
                    current["presented_frame"] != head["presented_frame"] and scanout() != before)

        wait_for(changed)
        consumer.stdin.write(b"displayed\n")

    def live(checkpoint, *, temperature=False):
        first_frame()
        expect(checkpoint)
        if temperature:
            calibration()
            retint(b"warm", 3000)
        expect(b"updated")
        frame_received()
        expect(b"owners")
        if temperature:
            retint(b"neutral", 6500)
        expect(b"live")

    def alt(code):
        key(keyboard, e.KEY_LEFTALT, True)
        press(keyboard, code)
        key(keyboard, e.KEY_LEFTALT, False)

    hidden = 0

    def prompt():
        view = shown(len(tiles) + 1, layout, hidden=hidden, dialog=True)
        return view if view and view[1] not in tiles else None

    prompts = []

    def choose_source(*, row=e.KEY_1, cancel=False, policy=None):
        expect(b"prompt")
        windows, chooser = wait_for(prompt)
        assert all(tile in windows for tile in tiles) and chooser not in tiles + prompts
        prompts.append(chooser)
        frame = desktop(None, focused=True)
        if policy == "unselected":
            # Alt+S must not approve a default, even with a single window.
            alt(e.KEY_S)
            consumer.stdin.write(b"check\n")
            expect(b"pending")
        alt(row)
        desktop(frame, focused=True)
        assert prompt() == (windows, chooser)
        if policy == "withdraw":
            consumer.stdin.write(b"withdraw\n")
            expect(b"withdraw")
        elif policy in ("swapped", "reordered"):
            consumer.stdin.write(b"reload\n")
            expect(policy.encode())
            if policy == "reordered":
                assert prompt() == (windows, chooser)
                consumer.stdin.write(b"check\n")
                expect(b"pending")
        interrupt = policy in ("swapped", "withdraw")
        if cancel or interrupt:
            if cancel:
                press(keyboard, e.KEY_ESC)
            expect(b"select-returned")
            expect(b"interrupted" if interrupt else b"cancelled")
            expect(b"closed")
            expect(b"denied")
        else:
            alt(e.KEY_S)
            expect(b"selected")
        remaining = tiles[:1] if policy == "withdraw" else tiles
        assert wait_for(lambda: shown(len(remaining), layout, hidden=hidden))[0] == remaining
        consumer.stdin.write(b"dismissed\n")

    def add_peer():
        nonlocal tiles
        original = tiles[0]
        wait_for(lambda: shown(1) and not RECOLOR.exists())
        frame = desktop(None, focused=True)
        chord(keyboard, e.KEY_Y)
        desktop(frame, focused=True, ready=lambda: RECOLOR.is_fifo() and shown(2))
        tiles, _ = shown(2)
        assert tiles[0] == original
        # Both are normal, public clients. The second must be visible on
        # the physical desktop, never through a grant for the first.
        from PIL import Image
        path, _ = capture(keyboard, e.KEY_LEFTSHIFT, (1280, 720))
        try:
            with Image.open(path) as image:
                assert {image.getpixel((x, 360))[:3] for x in (320, 960)} == {PUBLIC[0], PRIVATE}
        finally:
            path.unlink()
        consumer.stdin.write(b"pair\n")

    def switch_prompt(current):
        chord(keyboard, e.KEY_LEFTCTRL, e.KEY_LEFTSHIFT, e.KEY_S)
        before = wait_for(current)
        consumer.stdin.write(b"switch\n")
        expect(b"blank")
        chord(keyboard, e.KEY_LEFTCTRL, e.KEY_LEFTSHIFT, e.KEY_S)
        alt(e.KEY_S)
        consumer.stdin.write(b"check\n")
        expect(b"pending")
        assert wait_for(current) == before

    def stop_share():
        chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_S)
        consumer.stdin.write(b"stop\n")
        expect(b"replaced")

    if OUTPUTS:
        def choice():
            return cast_outputs.shown(tiles, dialog=True)

        def approve(row):
            chooser = wait_for(choice)
            alt(row)
            assert wait_for(choice) == chooser
            alt(e.KEY_S)
            wait_for(lambda: cast_outputs.shown(tiles))

        expect(b"prompt")
        approve(e.KEY_1)
        expect(b"selected")
        consumer.stdin.write(b"dismissed\n")
        first_frame(full=True)
        switch_prompt(choice)
        approve(e.KEY_2)
        consumer.stdin.write(b"approved\n")
        expect(b"sample")
        expect(b"negotiated")
        expect(b"sized")
        expect(b"switched")
        switch_prompt(choice)
        stop_share()
        expect(b"disconnected")
        expect(b"denied")
        wait_for(lambda: cast_outputs.shown(tiles))
        assert consumer.wait(timeout=5) == 0
        return

    if WINDOWS:
        expect(b"denied")
        choose_source(cancel=True, policy="unselected")
        choose_source()
        first_frame(b"window", full=True)
        stop_share()
        frame = desktop(None, focused=True)
        chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_M)
        layout = "master-stack"
        desktop(frame, focused=True, ready=lambda: shown(1))
        add_peer()
        # The chooser must get a key while the other tile remains covered.
        # Escape restores the expanded owner, not the previously hidden tile.
        for code in (e.KEY_M, e.KEY_F):
            pair, owner = wait_for(lambda: shown(2))
            assert pair == tiles
            frame = desktop(None, focused=True)
            chord(keyboard, code)
            hidden = 1
            tiles = [owner]
            desktop(frame, focused=True, ready=lambda: shown(1, hidden=1) == (tiles, owner))
            consumer.stdin.write(b"expanded\n")
            choose_source(cancel=True)
            frame = desktop(None, focused=True)
            chord(keyboard, code)
            hidden = 0
            tiles = pair
            desktop(frame, focused=True, ready=lambda: shown(2) == (pair, owner))
        consumer.stdin.write(b"restored\n")
        choose_source(row=e.KEY_2, policy="withdraw")
        add_peer()
        choose_source(row=e.KEY_2)
        expect(b"withdraw")
        expect(b"denied")
        add_peer()
        # Monitor is row 1 in the mixed chooser, then the two windows.
        choose_source(row=e.KEY_2)
        first_frame(b"window")
        frame_received()
        expect(b"mixed")
        switch_prompt(prompt)
        # The original mixed request chose a window. A switch keeps the
        # same source type and receiver, so its row 2 is the second window.
        alt(e.KEY_2)
        alt(e.KEY_S)
        assert wait_for(lambda: shown(2))[0] == tiles
        consumer.stdin.write(b"approved\n")
        frame_received()
        expect(b"switched")
        expect(b"paused")
        switch_prompt(prompt)
        press(keyboard, e.KEY_ESC)
        assert wait_for(lambda: shown(2))[0] == tiles
        consumer.stdin.write(b"cancelled\n")
        expect(b"denied")
        expect(b"disconnected")
        choose_source(row=e.KEY_2)
        first_frame(b"window")
        expect(b"withdraw")
        expect(b"denied")
        expect(b"disconnected")
        expect(b"quiet")
        assert consumer.wait(timeout=10) == 0
        assert wait_for(lambda: shown(1))[0] == tiles[:1]
        return

    choose_source(cancel=True)
    choose_source()
    first_frame()
    expect(b"paused")
    expect(b"denied")
    expect(b"updated")
    frame_received()
    expect(b"resumed")
    expect(b"owners")
    expect(b"detached")
    expect(b"closed")
    expect(b"denied")
    expect(b"owners")

    choose_source(policy="swapped")
    expect(b"replaced")
    choose_source(policy="reordered")
    first_frame()
    expect(b"repeated")
    expect(b"reload-rejected")
    expect(b"updated")
    frame_received()
    expect(b"owners")
    expect(b"restored")
    expect(b"replaced")
    expect(b"disconnected")

    def retune(mode):
        before, = native()["outputs"]
        consumer.stdin.write(mode.encode() + b"\n")
        expect(mode.encode())

        def verified():
            head, = native()["outputs"]
            assert head["generation"] == before["generation"]
            signal = head["signal"]
            assert signal["requested"] == mode
            if not signal["settled"]:
                return False
            assert head["presented_frame"] > before["presented_frame"]
            assert signal["presented"] == "sdr" and signal["format"] == "XR24"
            assert signal["fallback_reason"] == (None if mode == "sdr" else "edid")
            return True

        wait_for(verified)

    choose_source()
    first_frame()
    retune("sdr")
    expect(b"denied")
    expect(b"replaced")
    expect(b"disconnected")
    retune("hdr")
    expect(b"replaced")
    print("cast: live signal reload closed the grant before fresh approval")
    choose_source()
    live(b"reload-rejected", temperature=True)
    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_S)
    consumer.stdin.write(b"stop\n")
    expect(b"denied")
    expect(b"withdrawn")
    expect(b"drained")
    retint(b"warm-shot", 3000)
    # Same public blue patch as the live receiver. The other tile must
    # still be masked on the local PNG after Stop.
    from PIL import Image
    path, _ = capture(keyboard, e.KEY_LEFTSHIFT, (1280, 720))
    try:
        with Image.open(path) as image:
            pixels = {image.getpixel((x, 360))[:3] for x in (320, 960)}
            assert PUBLIC[3] in pixels and PRIVATE not in pixels
    finally:
        path.unlink()
    retint(b"neutral-shot", 6500)
    expect(b"replaced")

    choose_source()
    live(b"retired")
    before = inventory()
    chord(keyboard, e.KEY_L)
    consumer.stdin.write(b"lock\n")
    expect(b"denied")
    expect(b"withdrawn")
    expect(b"drained")
    revision = wait_for(lambda: locked(before))
    consumer.stdin.write(b"covered\n")
    expect(b"absent")
    expect(b"quiet")
    assert consumer.wait(timeout=10) == 0
    assert locked(before) == revision


def single(keyboard):
    start(export=False)
    check_environment()
    frame = desktop(None, focused=True, ready=lambda: ADVANCE.is_fifo() and (WINDOWS or RECOLOR.is_fifo()))
    chord(keyboard, e.KEY_SPACE)
    frame = desktop(frame, focused=True)
    layout = "master-stack"
    if WINDOWS:
        chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_M)
        desktop(frame, focused=True)
        layout = "monocle"
    tiles, _ = wait_for(lambda: shown(1 if WINDOWS else 2, layout))
    return tiles, layout


def main(keyboard):
    wait_for((RUNTIME / "bus").is_socket)
    if OUTPUTS:
        tiles, layout = cast_outputs.start(), None
        check_environment()
    else:
        tiles, layout = single(keyboard)
    options = pilot()
    options["env"].update(DBUS_SESSION_BUS_ADDRESS=BUS, PYTHONPATH=os.environ["PYTHONPATH"])
    with Popen([INSTALLED / "cast-python", __file__, "--consumer"], stdin=PIPE, stdout=PIPE,
               stderr=DEVNULL, bufsize=0, **options) as consumer:
        try:
            workflow(keyboard, consumer, tiles, layout)
        finally:
            if consumer.poll() is None:
                consumer.kill()


if __name__ == "__main__":
    require_guest()
    args = sys.argv[1:]
    if len(args) == 2 and args[0] == "--login":
        login(args[1])
    elif len(args) == 2 and args[0] == "--tile" and args[1] in ("public", "private", "peer"):
        tile(args[1])
    elif args == ["--consumer"]:
        import gi
        gi.require_version("Gst", "1.0")
        from gi.repository import Gio, GLib, Gst
        Gst.init(None)
        try:
            consume()
        except FrameTimeout:
            raise SystemExit(FRAME_EXPIRED) from None
    elif not args and os.getuid() == os.geteuid() == 0:
        with devices(keys=KEYS) as (keyboard, _), open_pad(), redirect_stdout(None):
            main(keyboard)
        if OUTPUTS:
            print("cast: two monitors, same receiver; black on both prompts; stop retired the chooser and video")
        elif WINDOWS:
            print("cast: Monocle, maximized, fullscreen; same receiver blanked, switched then cancelled; three withdrawals")
        else:
            print("cast: ICC valid/broken/missing checked; calibrated SDR flips, rollback and removal kept monitor video unchanged")
            print("cast: equivalent reloads preserved consent and video; policy changes, stop and lock revoked access")
    else:
        raise SystemExit("invalid cast guest invocation")
