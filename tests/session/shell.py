"""Real Waybar and mako in the disposable VKMS login, with foot underneath."""

from configparser import ConfigParser
from functools import cache
import json
import os
from pathlib import Path
import re
import signal
from subprocess import PIPE, Popen, check_output, run
import sys
from time import monotonic, sleep
import tty

from evdev import ecodes as e

from apps import Status, close, running, trace_event
from desktop import KEYS, PID, chord, desktop, empty_tail, framed, idle_head
from lock import press, wait_for
from login import CONFIG, INSTALLED, check_environment, launch
from native import devices, key
from pad import open_pad
from session import (
    DISPLAY, LOG, RUNTIME, diagnostic, pilot, seat, single_head, snapshot, start, vkms_port,
)


SCRIPT = [sys.executable, __file__]
BUS = f"unix:path={RUNTIME}/bus"
BAR = RUNTIME / "waybar.trace"
MAKO = RUNTIME / "mako.trace"
FOOT = RUNTIME / "foot.trace"
PROBE = RUNTIME / "foot-input"
STATUS = RUNTIME / "waybar.jsonl"
SETTINGS = RUNTIME / "settings"


def login(connector):
    assert os.getuid() == 1000 and os.ttyname(0) == "/dev/tty1"
    entry = ConfigParser(interpolation=None)
    entry.read(INSTALLED / "yambaru.desktop")
    config = SETTINGS / CONFIG
    config.parent.mkdir(parents=True)
    settings = (RUNTIME / "output.toml").read_text()
    assert connector in settings
    shell = [[*SCRIPT, "--client", name] for name in ("waybar", "mako")]
    config.write_text(settings + f'''
[desktop]
shell = {json.dumps(shell)}
autostart = {json.dumps([[*SCRIPT, "--client", "foot"]])}

[[keyboard.extra_bindings]]
code = {e.KEY_D}
modifiers = ["super"]
action = "toggle-deck"
''')
    # The vertical label determines the height. Changing layout must grow
    # or shrink the strip and give the difference to the terminal.
    (SETTINGS / "waybar.json").write_text(json.dumps({
        "layer": "top", "position": "top", "exclusive": True,
        "modules-left": ["ext/workspaces"],
        "ext/workspaces": {"disable-scroll": True},
        "modules-center": ["custom/yam"],
        "custom/yam": {
            "exec": 'yam waybar | tee "$XDG_RUNTIME_DIR/waybar.jsonl"',
            "return-type": "json", "format": "{text}", "rotate": 90, "tooltip": False,
        },
    }))
    (SETTINGS / "style.css").write_text('''
* { font-family: monospace; min-height: 0; padding: 0; }
#custom-yam.active { padding-top: 32px; }
''')
    (SETTINGS / "mako.conf").write_text('''
layer=overlay
anchor=bottom-right
margin=0
padding=24
on-button-left=dismiss
''')
    launch([entry["Desktop Entry"]["Exec"]], dict(
        os.environ, XDG_CONFIG_HOME=str(SETTINGS), DBUS_SESSION_BUS_ADDRESS=BUS))


# Keep only surface transactions and focus destinations, not key arrays,
# pointer coordinates, titles, data offers or general application logs.
WIRE = (
    r"(zwlr_layer_shell_v1[@#][0-9]+\.get_layer_surface|"
    r"zwlr_layer_surface_v1[@#][0-9]+\.(set_anchor|set_exclusive_zone|ack_configure|destroy)|"
    r"ext_workspace_handle_v1[@#][0-9]+\.(name|state)|ext_workspace_manager_v1[@#][0-9]+\.done|"
    r"ext_workspace_group_handle_v1[@#][0-9]+\.(output_enter|workspace_enter)|"
    r"wl_shm_pool[@#][0-9]+\.create_buffer|wl_callback[@#][0-9]+\.done|"
    r"wl_buffer[@#][0-9]+\.destroy|"
    r"wl_surface[@#][0-9]+\.(frame|attach|commit|destroy|set_buffer_scale|set_buffer_transform)|"
    r"wp_viewporter[@#][0-9]+\.get_viewport|wp_viewport[@#][0-9]+\.(set_source|set_destination|destroy)|"
    r"xdg_wm_base[@#][0-9]+\.get_xdg_surface|"
    r"xdg_surface[@#][0-9]+\.(get_toplevel|configure|ack_configure|set_window_geometry)|"
    r"xdg_toplevel[@#][0-9]+\.(configure|set_app_id|close))\([^)]*\)|"
    r"wl_(keyboard|pointer)[@#][0-9]+\.enter\([0-9]+, wl_surface[@#][0-9]+,"
)


def reader():
    # Only foot's direct child sees the synthetic byte. Never echo or log it.
    assert os.getuid() == 1000 and os.ttyname(0).startswith("/dev/pts/")
    assert os.getppid() == int(running(FOOT).name)
    tty.setraw(0)
    with PROBE.open("x") as marker:
        marker.write("ready")
    if os.read(0, 1) != b"a":
        raise SystemExit("unexpected terminal input")
    PROBE.write_text("received")
    signal.pause()


def client(name):
    assert os.getuid() == 1000 and os.environ["DBUS_SESSION_BUS_ADDRESS"] == BUS
    if name == "foot":
        assert "WAYLAND_SOCKET" not in os.environ and os.environ["WAYLAND_DISPLAY"] == DISPLAY
        # No titlebar subsurface or grid rounding: the root itself must fill
        # the work area. Still check what foot actually commits below.
        args = ["--app-id=foot", "--override=csd.preferred=none", "--override=resize-by-cells=no",
                "--", *SCRIPT, "--reader"]
    else:
        assert os.get_inheritable(int(os.environ["WAYLAND_SOCKET"]))
        args = {
            "waybar": ["-c", SETTINGS / "waybar.json", "-s", SETTINGS / "style.css"],
            "mako": ["-c", SETTINGS / "mako.conf"],
        }[name]
    (RUNTIME / f"{name}.pid").write_text(str(os.getpid()))
    # The filter gets neither the private socket nor its environment. Exec
    # the stock client in place so its PID is the compositor's direct child.
    with (RUNTIME / f"{name}.trace").open("xb") as trace:
        sink = Popen(["grep", "--line-buffered", "-Eo", WIRE], stdin=PIPE, stdout=trace,
                     env={"PATH": os.environ["PATH"]})
        os.dup2(sink.stdin.fileno(), 2)
    os.environ["WAYLAND_DEBUG"] = "client"
    os.execvp(name, [name, *args])


def layer(path, level, anchor):
    pattern = (rf"zwlr_layer_shell_v1[@#]\d+\.get_layer_surface\(new id "
               rf"(zwlr_layer_surface_v1[@#]\d+), (wl_surface[@#]\d+), [^,]+, {level},")
    trace_event(path, pattern.encode())
    role, surface = re.search(pattern, path.read_text()).groups()
    trace_event(path, rf"{role}\.set_anchor\({anchor}\)".encode())
    trace_event(path, rf"{role}\.ack_configure\(".encode())
    return role, surface


def painted(trace, surface, size=None, offset=0):
    # Require an attach and frame request on the same commit of this root.
    # Registry roundtrips, cursor buffers and callbacks on other roots don't count.
    attachments = re.compile(rf"{surface}\.attach\((wl_buffer[@#]\d+),")
    frames = re.compile(rf"{surface}\.frame\(new id (wl_callback[@#]\d+)\)")
    start = offset
    for commit in re.compile(rf"{surface}\.commit\(\)").finditer(trace, offset):
        attach = attachments.search(trace, start, commit.start())
        callback = frames.search(trace, start, commit.start())
        start = commit.end()
        if not attach or not callback or trace.find(f"{callback[1]}.done(", start) < 0:
            continue
        if size is None:
            return True
        # On restore, Waybar can reuse an earlier buffer. Its ID may also
        # have been recycled, so use the last allocation before this attach.
        prefix = f".create_buffer(new id {attach[1]}, "
        allocation = trace.rfind(prefix, 0, attach.start())
        if allocation >= 0 and re.compile(rf"\d+, {size[0]}, {size[1]},").match(
                trace, allocation + len(prefix)):
            return True
    return False


@cache
def foot_surface():
    # The login has exactly one toplevel. `framed` has already observed its enter.
    return re.search(r"wl_keyboard[@#]\d+\.enter\(\d+, (wl_surface[@#]\d+),", FOOT.read_text())[1]


def resized(offset, height):
    # Replay from allocation, not just the resize: foot can reuse a shm
    # buffer, scale or viewport from before the triggering action.
    trace = FOOT.read_text()
    root = foot_surface()
    role = re.search(rf"\.get_xdg_surface\(new id (xdg_surface[@#]\d+), {root}\)", trace)
    if not role:
        return False
    xdg = role[1]
    top = re.search(rf"{xdg}\.get_toplevel\(new id (xdg_toplevel[@#]\d+)\)", trace)
    if not top:
        return False

    buffers = {}
    offers = {}
    target = acknowledged = False
    scale, transform = 1, 0
    viewport = source = destination = geometry = None
    pixels = callback = waiting = None
    attached = presented = False
    # Filtered enter events end before their payload, without a closing ')'.
    for row in re.finditer(r"(\w+[@#]\d+)\.(\w+)\(([^)\n]*)\)", trace):
        obj, event, values = row.groups()
        args = values.split(", ")
        if obj == top[1] and event == "configure":
            target = row.start() >= offset and int(args[1]) == height
        elif obj == xdg:
            if event == "configure":
                offers[args[0]] = target
                target = False
            elif event == "ack_configure":
                acknowledged = offers.pop(args[0], False)
            elif event == "set_window_geometry":
                geometry = int(args[1]), int(args[3])
        elif event == "create_buffer":
            buffers[args[0].removeprefix("new id ")] = int(args[3])
        elif obj in buffers and event == "destroy":
            del buffers[obj]
        elif event == "get_viewport" and args[1] == root:
            viewport = args[0].removeprefix("new id ")
        elif obj == viewport:
            if event == "set_source":
                source = None if float(args[3]) == -1 else (float(args[1]), float(args[3]))
            elif event == "set_destination":
                destination = None if int(args[1]) == -1 else int(args[1])
            elif event == "destroy":
                viewport = source = destination = None
        elif obj == root:
            if event == "set_buffer_scale":
                scale = int(args[0])
            elif event == "set_buffer_transform":
                transform = int(args[0])
            elif event == "attach":
                pixels = buffers.get(args[0])
                attached = True
            elif event == "frame":
                callback = args[0].removeprefix("new id ")
            elif event == "commit":
                # This VKMS head is unrotated. A crop must fit the actual
                # scaled attachment; destination, if set, is in surface units.
                extent = pixels / scale if pixels else 0
                y, crop = source or (0, extent)
                fits = (acknowledged and transform == 0 and 0 <= y < y + crop <= extent
                        and (destination or crop) == height and geometry in (None, (0, height)))
                if attached or not fits:
                    waiting = callback if attached and fits else None
                    presented = False
                attached, callback = False, None
        elif obj == waiting and event == "done":
            presented = True
            waiting = None
    return presented


def layouts(keyboard, head):
    role, surface = layer(BAR, 2, 13)  # top, anchored top + left + right
    desktop(None, focused=True, ready=lambda: framed("foot"))
    previous = 32  # exclude the empty widget before the first JSON update
    frame = owner = None
    status = bar = foot = 0
    for layout, *codes in (
        ("scroll",),
        ("master-stack", e.KEY_SPACE),
        ("deck", e.KEY_D),
        ("master-stack", e.KEY_D),
        ("grid", e.KEY_G),
        ("master-stack", e.KEY_G),
        ("monocle", e.KEY_LEFTSHIFT, e.KEY_M),
        ("master-stack", e.KEY_LEFTSHIFT, e.KEY_M),
    ):
        if codes:
            status, bar, foot = (path.stat().st_size for path in (STATUS, BAR, FOOT))
            chord(keyboard, *codes)
        # Read the actual custom module's pipe, not a second yam waybar process.
        trace_event(STATUS, rf'(?=.*"text":"1 {layout}")(?=.*Focused)'.encode(), status)
        event = json.loads(check_output(["yam", "desktop"], timeout=3, **pilot()))
        assert event["state"]["outputs"][0]["displayed"]["layout"] == layout
        with STATUS.open("rb") as lines:
            lines.seek(status)
            shown = Status([event], map(json.loads, lines), head["connector"]).shown(1, focused=True)
        assert owner is None or owner == shown
        owner = shown

        def changed():
            nonlocal previous
            trace = BAR.read_text()
            zones = re.findall(rf"{role}\.set_exclusive_zone\((-?\d+)\)", trace[bar:])
            if not zones:
                return False
            zone = int(zones[-1])
            if layout in ("deck", "grid", "monocle"):
                if not 32 < zone < previous:
                    return False
            elif zone <= previous:
                return False
            if not painted(trace, surface, (head["width"], zone), bar):
                return False
            if not resized(foot, head["height"] - zone):
                return False
            previous = zone
            return True

        frame = desktop(frame, focused=True, ready=changed)
        print("shell: Waybar", layout, "reserved", previous, "frame", frame)
        if layout == "scroll":
            # The first input of this login, after the occupied frame and
            # before any compositor shortcut. A stale receipt cannot arm it.
            wait_for(lambda: PROBE.exists() and PROBE.read_text() == "ready")
            press(keyboard, e.KEY_A)
            wait_for(lambda: PROBE.read_text() == "received")
            print("shell: foot received ordinary input under Waybar")
    return frame, previous, surface


def workspace_list(keyboard, frame):
    # Check the standard Wayland module independently of the custom module's
    # JSON pipe. Both handles must change in one batch on each real switch.
    trace_event(BAR, rb"ext_workspace_group_handle_v1[@#]\d+\.output_enter\(")
    trace_event(BAR, rb'ext_workspace_handle_v1[@#]\d+\.name\("2"\)')
    trace = BAR.read_text()
    home, tail = [re.search(rf'(ext_workspace_handle_v1[@#]\d+)\.name\("{n}"\)', trace)[1]
                  for n in (1, 2)]
    assert home != tail
    for handle in (home, tail):
        trace_event(BAR, rf"ext_workspace_group_handle_v1[@#]\d+\.workspace_enter\({handle}\)".encode())
    for keycode, source, target in ((e.KEY_PAGEDOWN, home, tail), (e.KEY_PAGEUP, tail, home)):
        offset = BAR.stat().st_size
        chord(keyboard, keycode)
        frame = desktop(frame, focused=target == home)
        trace_event(BAR, rf"{target}\.state\(1\)".encode(), offset)
        trace_event(BAR, rb"ext_workspace_manager_v1[@#]\d+\.done\(\)", offset)
        batch, _ = re.split(r"ext_workspace_manager_v1[@#]\d+\.done\(\)", BAR.read_text()[offset:], 1)
        assert f"{source}.state(0)" in batch and f"{target}.state(1)" in batch
    print("shell: Waybar tracked both workspace switches through the workspace protocol")
    return frame


def top_strip(mouse, zone):
    # Move from the client into the top strip, staying inside the bar's
    # horizontal span. Do not move again until the new frame has presented.
    state = seat()
    for dx, dy in ((4000, 4000), (-12, -4000), (0, 12)):
        if dx:
            mouse.write(e.EV_REL, e.REL_X, dx)
        mouse.write(e.EV_REL, e.REL_Y, dy)
        mouse.syn()
        state = seat(lambda s: s["motions"] > state["motions"])
    assert 0 < state["pointer"][1] < zone
    return state["pointer"]


def toggle_fullscreen(keyboard, frame, height):
    # Require a new configure, ack, matching attachment and frame callback
    # from foot. A cursor update or the earlier layout switch is not enough.
    offset = FOOT.stat().st_size
    chord(keyboard, e.KEY_F)
    return desktop(frame, focused=True, ready=lambda: resized(offset, height))


def bus(*argv):
    options = pilot()
    options["env"]["DBUS_SESSION_BUS_ADDRESS"] = BUS
    return check_output(argv, text=True, timeout=3, **options)


def notifications():
    return json.loads(bus("makoctl", "list", "-j"))


def broker(method):
    return bus("busctl", "--user", "call", "org.freedesktop.DBus", "/org/freedesktop/DBus",
               "org.freedesktop.DBus", method, "s", "org.freedesktop.Notifications").strip()


def notify(mouse, head, frame):
    # Ask the bus itself, before sending anything that might activate a different daemon.
    desktop(None, focused=True, ready=lambda: broker("NameHasOwner") == "b true")
    process = running(MAKO)
    assert "mako" in (process / "exe").readlink().name
    owner = broker("GetConnectionUnixProcessID")
    assert owner == f"u {process.name}", owner
    assert not notifications()
    summary = "Yambaru shell"
    number = int(bus("notify-send", "-p", "-t", "0", summary, "Click to dismiss"))
    role, surface = layer(MAKO, 3, 10)  # overlay, anchored bottom + right
    shown = desktop(frame, focused=True, ready=lambda: painted(MAKO.read_text(), surface))
    message, = notifications()
    assert number > 0 and message["id"] == number and message["summary"] == summary

    # Clamp into the corner and step inside the notification. Its actual
    # pointer enter must precede the click, not merely a cursor-plane flip.
    before = seat()
    for delta in (4000, -12):
        for axis in (e.REL_X, e.REL_Y):
            mouse.write(e.EV_REL, axis, delta)
        mouse.syn()
        before = seat(lambda s: s["motions"] > before["motions"])
    x, y = before["pointer"]
    assert 0 < head["width"] - x < 300 and 0 < head["height"] - y < 48
    trace_event(MAKO, rf"wl_pointer[@#]\d+\.enter\(\d+, {surface},".encode())
    offset, foot = MAKO.stat().st_size, FOOT.stat().st_size
    for down in (True, False):
        key(mouse, e.BTN_LEFT, down)
    trace_event(MAKO, rf"{role}\.destroy\(\)".encode(), offset)
    trace_event(MAKO, rf"{surface}\.destroy\(\)".encode(), offset)
    seat(lambda s: s["releases"] == before["releases"] + 1)
    assert not notifications() and message in json.loads(bus("makoctl", "history", "-j"))
    # Probe just inside the vacated rectangle, on a flip after the destroy.
    # A stale input region would still intercept this motion.
    frame = single_head(snapshot())["presented_frame"]
    mouse.write(e.EV_REL, e.REL_X, -2)
    mouse.syn()
    px, py = seat(lambda s: s["motions"] > before["motions"])["pointer"]
    assert head["width"] - 300 < px < x and py == y
    trace_event(FOOT, rf"wl_pointer[@#]\d+\.enter\(\d+, {foot_surface()},".encode(), foot)
    dismissed = desktop(frame, focused=True)
    print("shell: mako", number, "presented", shown, "dismissed", dismissed)
    return dismissed


def withdraw():
    assert os.getuid() == 1000
    process = running(BAR)
    fd = os.pidfd_open(int(process.name))
    try:
        assert "waybar" in (process / "exe").readlink().name
        assert f"PPid:\t{PID.read_text()}" in (process / "status").read_text().splitlines()
        signal.pidfd_send_signal(fd, signal.SIGINT)
    finally:
        os.close(fd)


def main():
    assert os.getuid() == 0 and vkms_port().is_file()
    with devices(keys=KEYS) as (keyboard, mouse), open_pad():
        # PAM can start pilot's user manager before its sockets target is ready.
        deadline = monotonic() + 8
        while not (RUNTIME / "bus").is_socket():
            if monotonic() >= deadline:
                raise TimeoutError("pilot user bus")
            sleep(0.02)
        start(export=False)
        check_environment()
        head = single_head(snapshot())
        frame, zone, panel = layouts(keyboard, head)
        bar, foot = running(BAR), running(FOOT)
        focused = seat()["focus"]
        enter = rf"wl_pointer[@#]\d+\.enter\(\d+, {panel},".encode()
        offset = BAR.stat().st_size
        point = top_strip(mouse, zone)
        trace_event(BAR, enter, offset)
        offset = FOOT.stat().st_size
        frame = toggle_fullscreen(keyboard, frame, head["height"])
        trace_event(FOOT, rf"wl_pointer[@#]\d+\.enter\(\d+, {foot_surface()},".encode(), offset)
        assert seat()["pointer"] == point and seat()["focus"] == focused
        frame = notify(mouse, head, frame)
        assert seat()["focus"] == focused
        point = top_strip(mouse, zone)
        offset = BAR.stat().st_size
        frame = toggle_fullscreen(keyboard, frame, head["height"] - zone)
        trace_event(BAR, enter, offset)
        assert running(BAR) == bar and running(FOOT) == foot
        assert seat()["pointer"] == point and seat()["focus"] == focused
        print("shell: fullscreen retained notifications and restored Waybar space")
        frame = workspace_list(keyboard, frame)
        assert seat()["focus"] == focused
        offset = FOOT.stat().st_size
        options = pilot()
        options["env"]["PYTHONPATH"] = os.environ["PYTHONPATH"]
        run([*SCRIPT, "--withdraw"], check=True, timeout=3, **options)
        restored = idle_head(frame, focused=True, ready=lambda: not bar.exists() and
                             resized(offset, head["height"]))
        assert seat()["focus"] == focused
        print("shell: foot regained full height", head["height"], "frame", restored["presented_frame"])
        close(keyboard, FOOT)
        empty_tail(restored, ready=lambda: not foot.exists())
        offset = LOG.stat().st_size
        chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_Q)
        print(diagnostic(offset, "desktop: clean exit"))


if __name__ == "__main__":
    if not (INSTALLED / "yambaru.desktop").is_file() or not Path("/run/start-yambaru").is_fifo():
        raise SystemExit("requires the disposable Yambaru session guest")
    if sys.argv[1:2] == ["--login"]:
        login(sys.argv[2])
    elif sys.argv[1:2] == ["--client"]:
        client(sys.argv[2])
    elif sys.argv[1:] == ["--reader"]:
        reader()
    elif sys.argv[1:] == ["--withdraw"]:
        withdraw()
    elif len(sys.argv) == 1:
        main()
    else:
        raise SystemExit("unexpected arguments")
