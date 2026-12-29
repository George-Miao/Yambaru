"""Observe the installed VKMS desktop through pilot's real AT-SPI registry."""

from configparser import ConfigParser
from contextlib import contextmanager, redirect_stdout
import json
import os
from pathlib import Path
import resource
from select import select
from subprocess import DEVNULL, PIPE, Popen, run
import sys
from time import monotonic

from evdev import ecodes as e

from desktop import KEYS, capture, chord, empty_tail, idle_head, inventory
from lock import press, wait_for
from login import CONFIG, INSTALLED, check_environment, launch, request_reload
from native import aim, devices, idle, key
from navigation import center_y, identity, receipt
from pad import open_pad
from session import (
    LOG, RUNTIME, clients, diagnostic, pilot, presented, seat, single_head, snapshot, start, vkms_port,
)


BUS = f"unix:path={RUNTIME}/bus"
SETTINGS = RUNTIME / "accessibility-settings"
PROFILE = SETTINGS / CONFIG
DISABLED = PROFILE.with_suffix(".disabled")


def require_guest():
    if not (__debug__ and Path(__file__).resolve().is_relative_to("/nix/store") and
            (INSTALLED / "accessibility-guest").samefile(__file__) and
            "yambaru.accessibility-test=1" in Path("/proc/cmdline").read_text().split() and
            Path("/run/start-yambaru").is_fifo() and
            (RUNTIME / "tty-session").stat().st_uid == 1000 and vkms_port().is_file()):
        raise SystemExit("requires the disposable accessibility guest")
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def login(connector):
    assert os.getuid() == 1000 and os.ttyname(0) == "/dev/tty1"
    entry = ConfigParser(interpolation=None)
    entry.read(INSTALLED / "yambaru.desktop")
    settings = (RUNTIME / "output.toml").read_text()
    assert connector in settings
    settings += f'''
[[keyboard.extra_bindings]]
code = {e.KEY_D}
modifiers = ["super"]
action = "enter-mode"
name = "AmberMap"
label = "Jade lantern"

[[keyboard.modes.AmberMap]]
code = {e.KEY_G}
action = "enter-mode"
name = "TealMap"
label = "Coral branch"

[[keyboard.modes.TealMap]]
symbol = "F6"
action = "toggle-maximized"
label = "Indigo tile"

# Blend the black client buffers with the desktop so raw SHM bytes cannot pass.
[scene.window]
opacity = 128

[desktop]
ipc_reload = true
ipc_pick_color = true
'''
    PROFILE.parent.mkdir(parents=True)
    PROFILE.write_text(settings + "screen_reader = true\n")
    DISABLED.write_text(settings + "screen_reader = false\n")
    launch([entry["Desktop Entry"]["Exec"]], dict(
        os.environ, XDG_CONFIG_HOME=str(SETTINGS), DBUS_SESSION_BUS_ADDRESS=BUS))


@contextmanager
def listener():
    options = pilot()
    del options["env"]["WAYLAND_DISPLAY"]
    options["env"]["DBUS_SESSION_BUS_ADDRESS"] = BUS
    with Popen(["yambaru-listen"], stdin=DEVNULL, stdout=PIPE, stderr=DEVNULL, **options) as process:
        fd = process.stdout.fileno()

        def expect(message):
            # Compare every byte in order. Never skip to a later matching line
            # or include received text, even malformed data, in diagnostics.
            pending = message.encode("ascii") + b"\n"
            deadline = monotonic() + 8
            while pending:
                remaining = deadline - monotonic()
                if remaining <= 0 or not select([fd], [], [], remaining)[0]:
                    raise TimeoutError("AT-SPI announcement")
                chunk = os.read(fd, len(pending))
                if not chunk:
                    raise EOFError("AT-SPI observer disconnected")
                if not pending.startswith(chunk):
                    raise AssertionError("unexpected AT-SPI announcement")
                pending = pending[len(chunk):]

        try:
            expect("READY")
            yield expect
            process.terminate()
            assert process.wait(timeout=3) == 0
            assert not os.read(fd, 1), "extra AT-SPI announcement"
        finally:
            if process.poll() is None:
                process.kill()


def frame(pair):
    pair.send("frame")
    pair.wait("frame", client="A", id=0)


def focused(window):
    return f"Display 1. Workspace 1. Window {window['slot'] + 1} focused."


def focus_and_switch(keyboard, pair, expect, head, first, second):
    # The pair maps A, then B. Cross-check the anonymous window numbers
    # against the displayed placements and actual wl_keyboard destinations.
    original = seat()["focus"]
    chord(keyboard, e.KEY_LEFT)
    pair.wait("keyboard_enter", client="A")
    frame(pair)
    head = idle_head(head["presented_frame"], focused=True)
    assert inventory(head)[-1] == first
    owner = seat()["focus"]
    assert owner != original
    expect(focused(first))
    for code in (e.KEY_O, e.KEY_P, e.KEY_A, e.KEY_L):
        press(keyboard, code)
        for down in (True, False):
            pair.wait("key", client="A", key=code, pressed=down)

    # Each preview changes the announced row, never the keyboard owner.
    # Fence each physical press with a fresh surface callback before release.
    key(keyboard, e.KEY_LEFTALT, True)
    try:
        for target, item in ((second, 2), (first, 1), (second, 2)):
            key(keyboard, e.KEY_TAB, True)
            seat(lambda s: s["keys_down"] == 2)
            key(keyboard, e.KEY_TAB, False)
            frame(pair)
            state = snapshot(lambda n: presented(n, head["presented_frame"]) and
                             n["seat"]["keys_down"] == 1)
            assert state["seat"]["focus"] == owner
            shown = single_head(state)
            assert shown["workspace"] == head["workspace"]
            head = shown
            expect(f"Window switcher. Window {target['slot'] + 1}, item {item} of 2.")
    finally:
        key(keyboard, e.KEY_LEFTALT, False)
    pair.wait("keyboard_enter", client="B")
    head = idle_head(head["presented_frame"], focused=True)
    assert seat()["focus"] == original and inventory(head)[-1] == second
    expect(focused(second))
    return head


def dialogs(keyboard, pair, expect, head, window):
    owner = seat()["focus"]
    page = "Keyboard mode. Page 1 of 1. Press a shortcut or Escape."
    for code, mode, message, held in (
        (e.KEY_F1, "help", "Shortcut help. Type to filter. Escape closes.",
         (e.KEY_X, e.KEY_BACKSPACE)),
        (e.KEY_D, "key-mode", page, (e.KEY_G,)),
    ):
        chord(keyboard, code)
        pair.wait("key", client="B", key=e.KEY_LEFTMETA, pressed=False)
        shown, live = receipt(head["presented_frame"], mode)
        assert live["focus"] == owner
        expect(message)
        pair.events.clear()
        if mode == "help":
            for letter in (e.KEY_J, e.KEY_A, e.KEY_D, e.KEY_E):
                press(keyboard, letter)
        # Holding the typo and correction together distinguishes the last
        # edit from any of the preceding single-letter presses.
        for letter in held:
            key(keyboard, letter, True)
        seat(lambda s: s["keys_down"] == len(held))
        for letter in reversed(held):
            key(keyboard, letter, False)
        frame(pair)
        edited, live = receipt(shown["presented_frame"], mode)
        assert live["focus"] == owner
        # Filtering by the synthetic label must be silent. The nested list,
        # although it has identical public wording, is a distinct dialog.
        if mode == "key-mode":
            expect(page)
        press(keyboard, e.KEY_ESC)
        restored = idle_head(edited["presented_frame"], focused=True)
        assert restored["workspace"] == head["workspace"] and seat()["focus"] == owner
        expect(focused(window))
        pair.sync()
        assert not pair.all("key") and not pair.all("keyboard_leave")
        head = restored
    return head


def overview(keyboard, pair, expect, head, window, tail):
    owner = seat()["focus"]
    shown = head
    chord(keyboard, e.KEY_O)
    pair.wait("key", client="B", key=e.KEY_LEFTMETA, pressed=False)
    for number in (1, 2):
        if number == 2:
            press(keyboard, e.KEY_DOWN)
        shown, live = receipt(shown["presented_frame"], "overview", number=number)
        assert live["focus"] == owner
        expect(f"Overview. Workspace {number} selected.")
    press(keyboard, e.KEY_ENTER)
    pair.wait("keyboard_leave", client="B")
    away = idle_head(shown["presented_frame"], focused=False, retired={identity(head["workspace"])})
    assert identity(away["workspace"]) == identity(tail)
    expect("Display 1. Workspace 2. No window focused.")
    chord(keyboard, e.KEY_PAGEUP)
    pair.wait("keyboard_enter", client="B")
    home = idle_head(away["presented_frame"], focused=True, retired={identity(tail)})
    assert identity(home["workspace"]) == identity(head["workspace"])
    assert seat()["focus"] == owner and inventory(home)[-1] == window
    expect(focused(window))
    return home


def reference_pixel(keyboard, head, pointer):
    from PIL import Image

    # The guest has a single upright output at the origin. The direct
    # screenshot shortcut excludes the cursor and checks the private PNG.
    point = tuple(int(v * head["scale"] + 0.5) for v in pointer)
    path, _ = capture(keyboard, e.KEY_LEFTSHIFT, (head["width"], head["height"]))
    try:
        with Image.open(path) as image:
            rgb = list(image.getpixel(point)[:3])
    finally:
        path.unlink()
    assert rgb[0] != rgb[2]
    return rgb


def color_picker(keyboard, mouse, pair, expect, head, epoch, window):
    center_y(mouse)
    before = aim(mouse)
    frame(pair)
    files = set(RUNTIME.iterdir())
    rgb = reference_pixel(keyboard, head, before["pointer"])
    idle(seat(lambda s: not s["keys_down"]))
    pair.sync()
    pair.events.clear()

    def check(status, data, **fields):
        assert status == (1 if "error" in fields else 0)
        assert data.endswith(b"\n") and data.count(b"\n") == 1
        try:
            reply = json.loads(data)
        except ValueError:
            raise AssertionError("invalid picker reply") from None
        assert reply == {"version": 1, "id": 1, **fields}
        assert type(reply["version"]) is type(reply["id"]) is int
        if "rgb" in fields:
            assert type(reply["epoch"]) is int and all(type(c) is int for c in reply["rgb"])

    disabled = run(["yam", "pick-window"], capture_output=True, timeout=3, **pilot())
    check(disabled.returncode, disabled.stdout, type="error", error="unavailable")

    def choose(decision):
        pair.wait("pointer_leave", client="A")
        expect("Color picker. Click a pixel on a window. Escape cancels.")
        if decision == e.KEY_ESC:
            # Screenshot controls and a premature Enter cannot grant consent.
            for code in (e.KEY_C, e.KEY_ENTER):
                key(keyboard, code, True)
                seat(lambda s: s["keys_down"] == 1)
                key(keyboard, code, False)
                idle(seat(lambda s: not s["keys_down"]))
        key(mouse, e.BTN_LEFT, True)
        held = seat(lambda s: s["buttons_down"] == 1)
        assert not held["grabbed"] and held["focus"] == before["focus"]
        key(mouse, e.BTN_LEFT, False)
        # No speech during readback, and never the value itself. Only the
        # announcement of the presented chip permits a fresh confirmation.
        expect("Color selected. Enter shares the sRGB value. Escape cancels.")
        shown = seat()
        idle(shown)
        assert shown["focus"] == before["focus"] and shown["pointer"] == before["pointer"]
        assert set(RUNTIME.iterdir()) == files

    for decision in (e.KEY_ESC, e.KEY_ENTER):
        with Popen(["yam", "pick-color"], stdin=DEVNULL, stdout=PIPE, stderr=PIPE, **pilot()) as request:
            try:
                choose(decision)
                assert not select([request.stdout, request.stderr], [], [], 0)[0]
                key(keyboard, decision, True)
                try:
                    data, err = request.communicate(timeout=3)
                finally:
                    key(keyboard, decision, False)
            finally:
                if request.poll() is None:
                    request.kill()
        if decision == e.KEY_ESC:
            check(request.returncode, data, type="error", error="cancelled")
        else:
            check(request.returncode, data, type="picked-color", epoch=epoch, space="srgb", rgb=rgb)
            assert not err
        pair.wait("pointer_enter", client="A")
        expect(focused(window))
        restored = seat(lambda s: not s["keys_down"])
        idle(restored)
        assert restored["focus"] == before["focus"] and restored["pointer"] == before["pointer"]
        assert set(RUNTIME.iterdir()) == files

    for down in (True, False):
        key(keyboard, e.KEY_A, down)
        pair.wait("key", client="B", key=e.KEY_A, pressed=down)
    pair.sync()
    assert not pair.all("button") and not pair.all("keyboard_leave")
    assert not pair.all("keyboard_enter") and not pair.all("enter_key")
    assert [(ev["client"], ev["key"], ev["pressed"]) for ev in pair.all("key")] == [
        ("B", e.KEY_A, True), ("B", e.KEY_A, False),
    ]


def main(keyboard, mouse):
    wait_for((RUNTIME / "bus").is_socket)
    start(export=False)
    check_environment()
    with clients() as pair:
        head = idle_head(None, focused=True)
        epoch, _, (home, tail), second = inventory(head)
        first, = [p["window"] for p in home["placements"] if p["window"] != second]
        assert not tail["placements"]
        assert request_reload() == epoch
        with listener() as expect:
            # Only screen_reader differs. A rejected reload must not end the
            # existing AT-SPI registration or suppress future announcements.
            run(["mv", DISABLED, PROFILE], check=True, timeout=3, **pilot())
            request_reload("rejected")
            head = focus_and_switch(keyboard, pair, expect, head, first, second)
            head = dialogs(keyboard, pair, expect, head, second)
            head = overview(keyboard, pair, expect, head, second, tail["key"])
            color_picker(keyboard, mouse, pair, expect, head, epoch, second)
    empty_tail(head)
    offset = LOG.stat().st_size
    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_Q)
    diagnostic(offset, "desktop: clean exit")


if __name__ == "__main__":
    require_guest()
    args = sys.argv[1:]
    if len(args) == 2 and args[0] == "--login":
        login(args[1])
    elif not args and os.getuid() == os.geteuid() == 0:
        with redirect_stdout(None), devices(keys=KEYS) as (keyboard, mouse), open_pad():
            try:
                main(keyboard, mouse)
            except (TimeoutError, AssertionError) as error:
                # Shared client and snapshot helpers attach raw event records
                # on failure. Keep the checkpoint traceback, never the record.
                if error.args and not isinstance(error.args[0], str):
                    error.args = ("private guest checkpoint",)
                raise
        print("accessibility: anonymous focus, workspace, overview, switcher and private dialogs")
        print("accessibility: confirmed sRGB sample")
    else:
        raise SystemExit("invalid accessibility guest invocation")
