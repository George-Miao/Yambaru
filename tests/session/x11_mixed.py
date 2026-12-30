"""Switch a real installed X11 application between two independent VKMS heads."""

from configparser import ConfigParser
from contextlib import redirect_stdout
from math import floor
import os
from pathlib import Path
import resource
import sys

from evdev import ecodes as e
from PIL import Image

from desktop import KEYS, aim_pointer, capture, chord, move_pointer, startup
from lock import inventory, native, press, wait_for
from login import CONFIG, INSTALLED, launch
from native import devices, key
from navigation import identity
from session import DISPLAY, LOG, RUNTIME, check_login, diagnostic, installed_ready
from x11 import satellite


START = Path("/run/start-yambaru")
PORT = Path("/sys/kernel/config/vkms/dual/connectors/v1/status")
CLIENT = RUNTIME / "x11-geometry"
SIZE = (1280, 720)
SCALE = 1.25


def require_guest():
    if not (__debug__ and Path(__file__).resolve().is_relative_to("/nix/store") and
            (INSTALLED / "x11-mixed-guest").samefile(__file__) and
            "yambaru.x11-mixed-test=1" in Path("/proc/cmdline").read_text().split() and
            START.is_fifo() and (RUNTIME / "tty-session").stat().st_uid == 1000 and
            not any(Path("/sys/class/net").glob("*/device")) and PORT.is_file()):
        raise SystemExit("requires the offline two-output X11 login guest")
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    card, = Path("/sys/bus/faux/devices/dual/drm").glob("card[0-9]*")
    ports = sorted(card.glob("card*-Virtual-*/status"))
    assert len(ports) == 2 and all(p.read_text().strip() == "connected" for p in ports)
    return tuple(p.parent.name.split("-", 1)[1] for p in ports)


def login(first, second):
    assert os.getuid() == 1000 and os.ttyname(0) == "/dev/tty1"
    entry = ConfigParser(interpolation=None)
    entry.read(INSTALLED / "yambaru.desktop")
    settings = (RUNTIME / "output.toml").read_text()
    assert first in settings
    settings += f'scale = {SCALE}\n[outputs."{second}"]\nmode = "sdr"\nscale = 1\n'
    settings += startup(["wish", str(INSTALLED / "x11-scale.tcl"), "-name", "xscale"])
    settings += f'xwayland = true\n[[desktop.rules]]\napp_id = "Xscale"\noutput = "{first}"\n'
    root = RUNTIME / "mixed"
    profile = root / CONFIG
    profile.parent.mkdir(parents=True)
    profile.write_text(settings)
    launch([entry["Desktop Entry"]["Exec"]], dict(os.environ, XDG_CONFIG_HOME=str(root)))


def heads(expected):
    def ready():
        state = native()
        if not state["active"] or state["seat"]["keys_down"]:
            return
        outputs = {h["connector"]: h for h in state["outputs"]}
        if outputs.keys() != expected.keys():
            return
        for name, head in outputs.items():
            if head["presented_frame"] is None or head.get("workspace", {}).get("mode") != "idle":
                return
            assert head["driver"] == "vkms" and head["scale"] == expected[name]
            assert (head["width"], head["height"]) == SIZE and head["refresh_mhz"] == 60000
            assert head["signal"]["presented"] == "sdr" and head["signal"]["format"] == "XR24"
        return outputs

    return wait_for(ready)


def placement(name, *, displayed=True, focused=True):
    def ready():
        desktop = inventory()
        state = desktop["state"]
        locations = [(o, w, p) for o in state["outputs"] for w in o["workspaces"]
                     for p in w["placements"]]
        if not locations:
            return
        (output, space, owner), = locations
        if output["connector"] != name or owner["displayed"] != displayed:
            return
        if focused and not (owner["focused"] and state["keyboard"] == output["key"]):
            return
        assert owner["home"] and owner["controller"] == displayed
        if displayed:
            assert space["key"] == output["displayed"]["workspace"]
        return desktop["epoch"], identity(space["key"]), owner["window"]

    return wait_for(ready)


def geometry():
    w, h, focus, keys, clicks, x, y = map(int, CLIENT.read_text().split())
    return (w, h), focus, keys, clicks, x, y


def check_image(keyboard, name, edits):
    # Tk's Configure and key bindings run before presentation. Use a fresh
    # output capture as the barrier, not widget size or a submitted buffer.
    right = ((0, 255, 0), (0, 255, 255), (255, 0, 255), (255, 255, 255))[edits]
    expected = [(255, 0, 0), right, (0, 0, 255), (255, 255, 0)]
    last = None

    def painted():
        nonlocal last
        state = native()
        head, = [h for h in state["outputs"] if h["connector"] == name]
        frame = head["presented_frame"]
        if frame == last or state["seat"]["keys_down"]:
            return False
        last = frame
        path, _ = capture(keyboard, e.KEY_LEFTSHIFT, SIZE)
        try:
            with Image.open(path) as image:
                for x, y in ((320, 180), (2, 2)):
                    pixels = [image.getpixel((i, j))[:3] for j in (y, SIZE[1] - 1 - y)
                              for i in (x, SIZE[0] - 1 - x)]
                    if pixels != expected:
                        return False
                return True
        finally:
            path.unlink()

    wait_for(painted)


def click(mouse, scale, origin):
    # Keep enough real clicks to distinguish doing either conversion first,
    # regardless of whether X truncates or rounds the final pixel. A single
    # coincident pixel (e.g. 256.85 at 125%) is not sufficient evidence.
    wrong = {(a, b) for a in (0, 0.5) for b in (0, 0.5)} if scale != 1 else set()
    state = native()["seat"]
    for index in range(32):
        x, y = state["pointer"]
        local = x - origin, y
        predicted = {case: tuple(floor(floor(v + case[0]) * scale + case[1]) for v in local)
                     for case in wrong}
        # Account for wl_fixed quantization followed by X integer conversion.
        pixels = [(floor(v * scale - 0.01), floor(v * scale + 0.51)) for v in local]
        before = geometry()[3]
        for down in (True, False):
            key(mouse, e.BTN_LEFT, down)
        wait_for(lambda: geometry()[3] > before)
        size, _, _, clicks, got_x, got_y = geometry()
        assert size == SIZE and clicks == before + 1
        for (lo, hi), actual in zip(pixels, (got_x, got_y)):
            assert lo <= actual <= hi, (pixels, got_x, got_y)
        wrong = {case for case, guess in predicted.items() if guess == (got_x, got_y)}
        if not wrong:
            return
        dx = 1 + index % 3
        dy = 2 - index % 2
        state = move_pointer(mouse, state, dx, -dy if y > SIZE[1] / (2 * scale) else dy)
    raise AssertionError(("could not distinguish early rounding", wrong))


def check_window(keyboard, mouse, name, scale, origin, step, owner):
    def fullscreen():
        return geometry()[0] == SIZE

    wait_for(fullscreen)
    if step == 1:
        check_image(keyboard, name, 0)
    # Click in client content, away from the entry. Verify local X coordinates,
    # not just a pointer update at the compositor's logical location.
    x = 3 * SIZE[0] // 4 if step == 2 else SIZE[0] // 4
    y = 3 * SIZE[1] // 4 if step == 3 else SIZE[1] // 4
    aim_pointer(mouse, (origin + (x + 1) / scale, (y - 1) / scale))
    click(mouse, scale, origin)
    assert placement(name) == owner
    wait_for(lambda: geometry()[1])
    press(keyboard, (e.KEY_A, e.KEY_B, e.KEY_C)[step - 1])
    wait_for(lambda: geometry()[2] == step)

    check_image(keyboard, name, step)
    print(f"X11: {name} at {scale:g}x, same window, full image, local click and entry focus",
          file=sys.stderr, flush=True)


def workflow(keyboard, mouse, first, second):
    START.write_text(first + "\n")
    wait_for(lambda: installed_ready() and (RUNTIME / "yambaru.sock").is_socket() and
             (RUNTIME / DISPLAY).is_socket())
    check_login()
    both = {first: SCALE, second: 1}
    original = heads(both)
    wait_for(CLIENT.exists)
    owner = placement(first)
    assert native()["seat"]["initial_placement"]["output"] == "matched"
    bridge = wait_for(satellite)
    chord(keyboard, e.KEY_F)
    check_window(keyboard, mouse, first, SCALE, 0, 1, owner)

    # A disconnected monitor's workspaces move before the survivor's tail.
    # The survivor keeps its position and focus, so select the borrowed space.
    PORT.write_text("2\n")
    remaining = heads({second: 1})
    assert remaining[second]["generation"] == original[second]["generation"]
    assert placement(second, displayed=False, focused=False) == owner
    # One scanout per head can be queued before unplug. Trigger two
    # distinct flips so the second was submitted after focus retirement.
    def next_flip():
        head, = native()["outputs"]
        assert head["connector"] == second
        if head["presented_frame"] > last:
            return head["presented_frame"]

    last = remaining[second]["presented_frame"]
    for x in (100, 200):
        aim_pointer(mouse, (SIZE[0] // SCALE + x, 100))
        last = wait_for(next_flip)
    chord(keyboard, e.KEY_PAGEUP)
    assert placement(second) == owner
    check_window(keyboard, mouse, second, 1, SIZE[0] // SCALE, 2, owner)

    PORT.write_text("1\n")
    returned = heads(both)
    assert returned[first]["generation"] > original[first]["generation"]
    assert returned[second]["generation"] == original[second]["generation"]
    assert placement(first, focused=False) == owner
    check_window(keyboard, mouse, first, SCALE, 0, 3, owner)
    assert satellite() == bridge
    offset = LOG.stat().st_size
    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_Q)
    diagnostic(offset, "desktop: clean exit")
    wait_for(lambda: not bridge.exists())


if __name__ == "__main__":
    first, second = require_guest()
    if sys.argv[1:] == ["--login", first]:
        login(first, second)
    elif len(sys.argv) == 1 and os.getuid() == os.geteuid() == 0:
        with devices(keys=KEYS) as (keyboard, mouse), redirect_stdout(None):
            workflow(keyboard, mouse, first, second)
        print("X11: dual VKMS mixed-scale unplug, move, return and shutdown")
    else:
        raise SystemExit("invalid X11 mixed-scale guest invocation")
