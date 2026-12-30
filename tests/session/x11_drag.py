"""Real GTK3 file-copy drags between two unprivileged login applications."""

from configparser import ConfigParser
from contextlib import redirect_stdout
import os
from pathlib import Path
import resource
import signal
from subprocess import run
import sys

from evdev import ecodes as e
from PIL import Image

from desktop import KEYS, aim_pointer, capture, chord, idle_head, startup
from lock import inventory, native, wait_for
from login import CONFIG, INSTALLED, launch
from native import devices, key
from pad import open_pad
from session import LOG, RUNTIME, diagnostic, pilot, start, vkms_port
from x11 import child, satellite


START = Path("/run/start-yambaru")
FROM_X11 = "yambaru.x11-source=1" in Path("/proc/cmdline").read_text().split()


def require_guest():
    if not (__debug__ and Path(__file__).resolve().is_relative_to("/nix/store") and
            (INSTALLED / "x11-drag-guest").samefile(__file__) and
            "yambaru.x11-drag-test=1" in Path("/proc/cmdline").read_text().split() and
            not any(Path("/sys/class/net").glob("*/device")) and START.is_fifo() and
            (RUNTIME / "tty-session").stat().st_uid == 1000 and vkms_port().is_file()):
        raise SystemExit("requires the offline X11 drag guest")
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def login(connector):
    assert os.getuid() == 1000 and os.ttyname(0) == "/dev/tty1"
    entry = ConfigParser(interpolation=None)
    entry.read(INSTALLED / "yambaru.desktop")
    settings = (RUNTIME / "output.toml").read_text()
    assert connector in settings
    source, target = ("x11", "wayland") if FROM_X11 else ("wayland", "x11")
    settings += startup(["yambaru-drop", source, "source"])
    settings += f'''xwayland = true
[[keyboard.extra_bindings]]
code = {e.KEY_Y}
modifiers = ["super"]
action = "spawn"
command = ["yambaru-drop", "{target}", "target"]
[[keyboard.extra_bindings]]
code = {e.KEY_Y}
modifiers = ["super", "shift"]
action = "spawn"
command = ["yambaru-drop", "wayland", "other"]
'''
    root = RUNTIME / "drops"
    profile = root / CONFIG
    profile.parent.mkdir(parents=True)
    profile.write_text(settings)
    launch([entry["Desktop Entry"]["Exec"]], dict(os.environ, XDG_CONFIG_HOME=str(root)))


def marked(event):
    return (RUNTIME / f"drop-{event}").is_file()


def expect(event):
    def ready():
        assert not marked("target-error"), "GTK rejected the data"
        return marked(event)

    ready.__name__ = event
    wait_for(ready)


def windows():
    output, = inventory()["state"]["outputs"]
    return [p["window"] for w in output["workspaces"] for p in w["placements"] if p["displayed"]]


def stop_xwayland():
    # Executed by the unprivileged login, never by the input controller.
    assert os.getuid() == os.geteuid() == 1000
    bridge = satellite()
    server = child(bridge, ("Xwayland", ".Xwayland-wrapped"))
    fd = os.pidfd_open(int(server.name))
    try:
        assert satellite() == bridge and child(bridge, ("Xwayland", ".Xwayland-wrapped")) == server
        signal.pidfd_send_signal(fd, signal.SIGTERM)
    finally:
        os.close(fd)


def third_window(keyboard):
    # Put all three clients on screen before pausing a source. A client
    # blocked in drag-data-get cannot acknowledge a new window size.
    before = idle_head(None, focused=True)
    chord(keyboard, e.KEY_SPACE)
    head = idle_head(before["presented_frame"], focused=True, ready=lambda:
                     inventory()["state"]["outputs"][0]["displayed"]["layout"] == "master-stack")
    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_Y)
    expect("other-ready")
    idle_head(head["presented_frame"], focused=True, ready=lambda: len(windows()) == 3)
    path, _ = capture(keyboard, e.KEY_LEFTSHIFT, (1280, 720))
    try:
        with Image.open(path) as image:
            def center(rgb):
                points = [(x, y) for y in range(30, 720, 60) for x in range(32, 1280, 64)
                          if image.getpixel((x, y))[:3] == rgb]
                assert len(points) > 16, (rgb, len(points))
                return tuple(sum(axis) // len(axis) for axis in zip(*points))

            return center((255, 0, 0)), center((0, 255, 0)), center((0, 0, 255))
    finally:
        path.unlink()


def overlap(mouse, start, end):
    aim_pointer(mouse, start)
    key(mouse, e.BTN_LEFT, True)
    try:
        wait_for(lambda: native()["seat"]["buttons_down"] == 1)
        aim_pointer(mouse, (start[0] + 45, start[1]))
        expect("other-begin")
        wait_for(lambda: native()["seat"]["drag"])
        aim_pointer(mouse, end)
        assert native()["seat"]["drag"] and not marked("source-end")
    finally:
        key(mouse, e.BTN_LEFT, False)
    expect("other-end")
    assert marked("other-failed") and not marked("other-offered") and not marked("other-sent")


def stop_bridge():
    bridge = satellite()
    options = pilot()
    options["env"]["PYTHONPATH"] = os.environ["PYTHONPATH"]
    run([sys.executable, __file__, "--stop-server"], check=True, timeout=3, **options)
    wait_for(lambda: not bridge.exists())
    for line in LOG.read_text(errors="replace").splitlines():
        if line.startswith("yambaru: xwayland-satellite exited:"):
            raise AssertionError(line)


def interrupt(mouse, operation, points):
    try:
        expect("source-waiting")
        assert marked("target-drop") and not marked("target-received")
        if operation == "overlap":
            overlap(mouse, points[2], points[1])
        elif operation == "withdraw":
            (RUNTIME / "drop-withdraw").touch()
            expect("target-hidden")
            expect("target-declined")
        else:
            assert operation == "server-exit"
            stop_bridge()
        assert not marked("source-sent") and not marked("target-received")
    finally:
        (RUNTIME / "drop-hold").unlink()


def drag(keyboard, mouse, operation):
    for event in ("source-begin", "source-sent", "source-offered", "source-failed", "source-end",
                  "source-copied", "target-accept", "target-reject", "target-leave", "target-drop",
                  "target-received", "target-declined", "source-waiting", "source-rejected"):
        (RUNTIME / f"drop-{event}").unlink(missing_ok=True)
    points = third_window(keyboard) if operation == "overlap" else None
    delayed = operation in ("overlap", "server-exit", "withdraw")
    if delayed:
        (RUNTIME / "drop-hold").touch()
    if operation == "target-exit":
        (RUNTIME / "drop-delay").touch()
    y = 85 if operation == "refuse" else 360
    start, end = points[:2] if points else ((240, y), (950, y))
    aim_pointer(mouse, start)
    key(mouse, e.BTN_LEFT, True)
    try:
        wait_for(lambda: native()["seat"]["buttons_down"] == 1)
        aim_pointer(mouse, (start[0] + 80, start[1]))
        expect("source-begin")
        if FROM_X11:
            # Let the X11 toolkit find the desktop beyond the source window.
            aim_pointer(mouse, (830, y))
        wait_for(lambda: native()["seat"]["drag"])
        aim_pointer(mouse, end)
        if operation == "refuse":
            expect("target-reject")
        else:
            expect("target-accept")
            expect("source-offered")
            if operation == "leave":
                aim_pointer(mouse, (290, y))
                expect("target-leave")
        held = native()["seat"]
        assert held["drag"] and held["buttons_down"] == 1 and held["grab_owner"] == "data_device"
        assert not any(marked(event) for event in ("source-sent", "source-failed", "source-end",
                                                  "target-drop", "target-received"))
        if operation == "early":
            (RUNTIME / "drop-early").touch()
            expect("source-rejected")
            assert not marked("target-drop") and not marked("source-sent")
            (RUNTIME / "drop-early").unlink()
        if operation == "source-exit":
            stop_bridge()
        if operation in ("source-exit", "early"):
            # The X reply can beat destruction of the Wayland source.
            expect("target-leave")
            wait_for(lambda: not native()["seat"]["drag"])
            assert native()["seat"]["buttons_down"] == 1
    finally:
        key(mouse, e.BTN_LEFT, False)
    if operation == "source-exit":
        released(operation)
        assert not marked("target-drop") and not marked("target-received")
        return
    if operation == "target-exit":
        expect("source-waiting")
        assert marked("target-drop") and not marked("target-received")
        (RUNTIME / "drop-withdraw").touch()
        expect("source-rejected")
        expect("source-end")
        assert not marked("source-sent") and not marked("target-received")
        (RUNTIME / "drop-withdraw").unlink()
        (RUNTIME / "drop-delay").unlink()
        released(operation)
        return
    if delayed:
        interrupt(mouse, operation, points)
    expect("source-end")
    if operation in ("copy", "overlap"):
        expect("target-received")
        assert marked("source-sent") and marked("source-copied") and marked("target-drop")
        assert not marked("source-failed")
    elif operation == "early":
        assert not marked("source-sent") and not marked("target-drop") and not marked("target-received")
    elif delayed:
        assert marked("source-failed") and not marked("target-received")
    else:
        assert marked("source-failed") and not marked("source-sent")
        assert not marked("target-drop") and not marked("target-received")
        if operation == "refuse":
            assert not marked("source-offered")
    assert not marked("target-duplicate") and not marked("target-error")
    released(operation)


def released(operation):
    wait_for(lambda: not native()["seat"]["buttons_down"])
    seat = native()["seat"]
    assert not seat["drag"] and not seat["grabbed"] and seat["presses"] == seat["releases"]
    print(f"X11: URI {operation} finished with the device released", file=sys.stderr, flush=True)


def start_target(keyboard, source):
    (RUNTIME / "drop-target-ready").unlink(missing_ok=True)
    head = idle_head(None, focused=True)
    chord(keyboard, e.KEY_Y)
    expect("target-ready")
    idle_head(head["presented_frame"], focused=True, ready=lambda: len(windows()) == 2)
    pair = windows()
    assert source in pair and len(pair) == 2 and pair[0] != pair[1]
    return pair, wait_for(satellite)


def verify_points(keyboard):
    # Confirm actual content under the source and target points, not just
    # GTK's asynchronous map or the intended desktop layout.
    path, _ = capture(keyboard, e.KEY_LEFTSHIFT, (1280, 720))
    try:
        with Image.open(path) as image:
            for y in (85, 360):
                assert image.getpixel((240, y))[:3] == (255, 0, 0)
                assert image.getpixel((950, y))[:3] == (0, 255, 0)
    finally:
        path.unlink()


def workflow(keyboard, mouse):
    start(export=False)
    expect("source-ready")
    idle_head(None, focused=True)
    source, = windows()
    pair, bridge = start_target(keyboard, source)
    verify_points(keyboard)
    for operation in ("refuse", "leave", "copy"):
        drag(keyboard, mouse, operation)
        wait_for(lambda: windows() == pair)
        assert satellite() == bridge
    if FROM_X11:
        drag(keyboard, mouse, "target-exit")
        wait_for(lambda: windows() == [source])
        pair, same = start_target(keyboard, source)
        assert same == bridge
        verify_points(keyboard)
        drag(keyboard, mouse, "copy")
        assert marked("source-retired")
        drag(keyboard, mouse, "early")
        drag(keyboard, mouse, "source-exit")
        wait_for(lambda: windows() == [window for window in pair if window != source])
    else:
        drag(keyboard, mouse, "overlap")
        wait_for(lambda: windows() == pair)
        assert satellite() == bridge
        verify_points(keyboard)
        drag(keyboard, mouse, "server-exit")
        wait_for(lambda: windows() == [source])
        pair, replacement = start_target(keyboard, source)
        assert replacement != bridge
        verify_points(keyboard)
        drag(keyboard, mouse, "copy")
        drag(keyboard, mouse, "withdraw")
        wait_for(lambda: windows() == [source])
        assert satellite() == replacement
        bridge = replacement
    offset = LOG.stat().st_size
    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_Q)
    diagnostic(offset, "desktop: clean exit")
    wait_for(lambda: not bridge.exists())


if __name__ == "__main__":
    require_guest()
    if len(sys.argv) == 3 and sys.argv[1] == "--login":
        login(sys.argv[2])
    elif sys.argv[1:] == ["--stop-server"]:
        stop_xwayland()
    elif len(sys.argv) == 1 and os.getuid() == os.geteuid() == 0:
        with devices(keys=KEYS) as (keyboard, mouse), open_pad(), redirect_stdout(None):
            workflow(keyboard, mouse)
        if FROM_X11:
            print("X11: X11 to native URI refusal, leave, copy, late reply, early drop, source exit and shutdown")
        else:
            print("X11: native to X11 URI refusal, leave, copy, overlap, restart, withdrawal and shutdown")
    else:
        raise SystemExit("invalid X11 drag guest invocation")
