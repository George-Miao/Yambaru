"""Root controls guest uinput. The compositor, yam and clients run as pilot."""

import math
from contextlib import contextmanager
from pathlib import Path
from subprocess import run

from evdev import UInput, ecodes as e

from devices import KEYBOARD, MOUSE, check_udev
from pad import open_pad
from session import (
    check_login, clients, lifecycle, presented, profile, reload_profile, seat,
    snapshot, start, wait_for_head,
)


URI = "file:///tmp/yambaru.txt"
TRANSFER = ("drop_performed", "drop", "sent", "payload", "finished")


def gain(dx, dy, elapsed):
    # Independent reference: evaluate displacement in IOHID units, then
    # divide by velocity. Both unaccelerated axes use 31 counts/mm.
    dpi = 31 * 25.4
    v = 0
    if 0 < elapsed <= 1_000_000:
        v = math.hypot(dx, dy) / dpi * 1e6 / elapsed * 67 / 123.4
    a, b, c = 62915 / 65536, (54395 / 65536)**2, (7864 / 65536)**3
    t = 465306 / 65536
    if v <= t:
        factor = a + b * v + c * v**2
    else:
        slope = a + 2 * b * t + 3 * c * t**2
        distance = a * t + b * t**2 + c * t**3 + slope * (min(v, 18) - t)
        if v > 18:
            distance = math.sqrt(distance**2 + 2 * distance * slope * (v - 18))
        factor = distance / v
    return factor * 96 / dpi * (0.95 * 1.1**2.38 + 0.05)


def calibrated(pair, before, after, previous):
    motion = pair.all("relative")
    assert motion and len(motion) == after["pad_motions"] - before["pad_motions"]
    x, y = before["pointer"]
    for ev in motion:
        assert ev["client"] == "A"
        raw_x, raw_y = ev["raw_dx"], ev["raw_dy"]
        stamp = ev["time_us"]
        scale = gain(raw_x, raw_y, stamp - previous if previous else 0)
        previous = stamp
        dx, dy = raw_x * scale, raw_y * scale
        # Wayland relative motion is quantized to wl_fixed (24.8).
        assert abs(ev["dx"] - dx) <= 1 / 256, (ev, dx)
        assert abs(ev["dy"] - dy) <= 1 / 256, (ev, dy)
        x, y = x + dx, y + dy
    assert math.dist(after["pointer"], (x, y)) < 1e-5, (after, x, y)
    return previous


def idle(state):
    assert state["buttons_down"] == state["keys_down"] == 0, state
    assert not state["drag"] and not state["grabbed"], state
    assert state["presses"] == state["releases"], state


def settled(pair, before, clicks=1):
    after = seat(lambda s: s["releases"] >= before["releases"] + clicks
                 and not s["grabbed"] and not s["drag"])
    pair.sync()
    idle(after)
    assert "grab_owner" not in after
    assert after["presses"] == before["presses"] + clicks
    assert after["pad_motions"] > before["pad_motions"]
    assert after["gain_applications"] == after["pad_motions"], after
    # Check navigation candidates plus focus on both sides of the socket.
    for field in ("swipes_3", "swipes_4", "focus"):
        assert after[field] == before[field], after
    assert not pair.all("keyboard_leave")
    return after


def key(device, code, down):
    device.write(e.EV_KEY, code, int(down))
    device.syn()


def aim(mouse):
    # Clamp at the left output edge, then move inside A. Don't assume the
    # mouse shares the touchpad profile or has a constant acceleration.
    for dx in (-4000, 24):
        old = seat()
        mouse.write(e.EV_REL, e.REL_X, dx)
        mouse.syn()
        new = seat(lambda s: s["motions"] > old["motions"])
        assert new["pad_motions"] == old["pad_motions"]
    x, y = new["pointer"]
    assert 0 < x < 100 and 0 < y < 320, new
    idle(new)
    return new


def controls(pair, mouse):
    before = aim(mouse)
    pair.sync()
    assert pair.all("pointer_enter")[-1]["client"] == "A"
    for down in (True, False):
        key(mouse, e.BTN_LEFT, down)
        pair.wait("button", client="A", button=e.BTN_LEFT, pressed=down)
    after = seat()
    idle(after)
    assert after["focus"] is not None and after["presses"] == before["presses"] + 1
    assert after["pad_motions"] == after["gain_applications"] == 0
    return after["focus"]


def point(pair, pad):
    pair.mode("observe")
    before = seat()
    tiny = pad.tiny()
    pair.wait("relative", client="A", time_us=tiny[-1])
    after = settled(pair, before, clicks=0)
    assert not pair.all("button")
    assert any(ev["time_us"] in tiny and ev["raw_dx"] == ev["raw_dy"] == 1
               and 0 < ev["dx"] < 1 and 0 < ev["dy"] < 1
               for ev in pair.all("relative"))
    return calibrated(pair, before, after, None)


def begin(pair, before, pad, pending=True):
    frames = pad.fast(pending)
    motions = frames if pending else frames[1:]
    press = pair.wait("button", client="A", button=e.BTN_LEFT, pressed=True)
    down = seat(lambda s: s["pad_motions"] >= before["pad_motions"] + len(motions))
    assert press["time"] == frames[0] // 1000, press
    assert down["last_press_us"] == frames[0], down
    assert down["first_motion_after_press_us"] == motions[0], down
    assert down["buttons_down"] == 1 and down["grabbed"], down
    # The data-device request may already have promoted the press by the
    # time of our first snapshot. Both fields must describe the same grab.
    assert down["grab_owner"] == ("data_device" if down["drag"] else "implicit")
    return motions


def selection(pair, mouse, pad, previous, *, pending):
    before = aim(mouse)
    pair.mode("select")
    motions = begin(pair, before, pad, pending)
    expected = [(t, 70, 0) for t in motions]
    if pending:
        # Resolve fine movement under the implicit selection grab too.
        for _ in range(6):
            expected.append((pad.frame(3, 1), 1, 0))
        pad.frame(0)
    else:
        # Releasing two fingers ends the grab while one is still down.
        pad.frame(1)
    selected = pair.wait("selection", client="A")
    after = settled(pair, before)
    if not pending:
        pad.frame(0)
    down, up = pair.all("button")
    assert down["pressed"] and not up["pressed"] and up["button"] == e.BTN_LEFT
    relative = pair.all("relative")
    assert down["seq"] < relative[0]["seq"] < up["seq"]
    assert [(ev["time_us"], ev["raw_dx"], ev["raw_dy"]) for ev in relative] == expected
    previous = calibrated(pair, before, after, previous)
    start_x = int(round(before["pointer"][0] * 256) // 2048)
    end_x = int(pair.all("motion")[-1]["x"] // 8)
    assert 0 <= start_x < end_x <= 50
    assert (selected["start"], selected["end"]) == (start_x, end_x), selected
    assert selected["text"] == ("0123456789" * 5)[start_x:end_x]
    return previous


def recontact(pair, mouse, pad):
    before = aim(mouse)
    pair.mode("observe")
    begin(pair, before, pad)
    again = pad.recontact()
    pair.wait("relative", client="A", time_us=again[-1])
    assert seat()["buttons_down"] == 1
    pad.frame(0)
    pair.wait("button", client="A", pressed=False)
    settled(pair, before)
    assert [ev["pressed"] for ev in pair.all("button")] == [True, False]


def drag(pair, mouse, pad, *, column=400):
    before = aim(mouse)
    pair.mode("drag")
    begin(pair, before, pad)
    request = pair.wait("drag", client="A")
    assert request["serial"] == pair.one("button", "A")["serial"]
    state = seat(lambda s: s["drag"])
    while state["pointer"][0] < column + 20:
        old = state["pad_motions"]
        for _ in range(3):
            pad.frame(3, 54)
        state = seat(lambda s: s["pad_motions"] >= old + 3)
    pair.wait("accepted", client="B")
    pair.sync()
    assert pair.all("drag_enter")[-1]["client"] == "B"
    assert state["drag"] and state["pointer"][0] < column + 300, state
    assert state["grab_owner"] == "data_device"
    return before


def drop(pair, mouse, pad):
    before = drag(pair, mouse, pad)
    finish_drop(pair, pad, before, seat()["pointer"][0] - 400)


def finish_drop(pair, pad, before, local_x):
    pad.continue_with(2)
    motion = pair.wait("drag_motion", client="B")
    assert motion["x"] > local_x
    assert seat()["drag"]
    pad.frame(0)
    pair.wait("finished", client="A")
    settled(pair, before)
    events = [pair.one(name, client) for name, client in zip(TRANSFER, "ABABA")]
    _, dropped, sent, payload, finished = events
    assert dropped["seq"] < sent["seq"] < payload["seq"] < finished["seq"]
    assert payload["uri"] == URI, payload
    assert not pair.all("cancelled")


def profiles(pair, mouse, pad, defaults):
    before = aim(mouse)
    pair.mode("observe")
    begin(pair, before, pad)
    reload_profile("""
[touchpad]
speed = -0.4

[pads."Yambaru Touchpad"]
speed = 0.3
resolution_x = 42
""")
    held = snapshot()
    assert held["seat"]["grabbed"] and held["seat"]["buttons_down"] == 1
    assert held["pads"] == defaults
    pad.frame(0)
    pair.wait("button", client="A", pressed=False)
    settled(pair, before)
    changed = snapshot(lambda n: n["pads"][0]["speed"] == 0.3)["pads"]
    assert changed[0]["resolution_x"] == 42
    assert changed[0]["resolution_source"] == "override"
    for field in ("tap_drag", "drag_lock", "tap", "native_drag"):
        assert changed[0][field] == defaults[0][field]

    reload_profile("[touchpad]\nspeed = 1.1\n", valid=False)
    assert snapshot()["pads"] == changed
    reload_profile("")
    profile(snapshot(lambda n: n["pads"] == defaults))


def console_chord(keyboard, function):
    codes = (e.KEY_LEFTCTRL, e.KEY_LEFTALT, function)
    for code in codes:
        key(keyboard, code, True)
    for code in reversed(codes):
        key(keyboard, code, False)


def console_switch(pair, keyboard, mouse):
    active = Path("/sys/class/tty/tty0/active")
    modifiers = (e.KEY_LEFTCTRL, e.KEY_LEFTALT)

    def forward(code, down):
        key(keyboard, code, down)
        pair.wait("key", client="A", key=code, pressed=down)

    # Either modifier alone leaves both edges of F2 with the client.
    for modifier in modifiers:
        forward(modifier, True)
        forward(e.KEY_F2, True)
        forward(e.KEY_F2, False)
        forward(modifier, False)

    before = wait_for_head()
    assert active.read_text().strip() == "tty1"
    for code in modifiers:
        forward(code, True)
    pair.events.clear()
    key(keyboard, e.KEY_F2, True)
    away = snapshot(lambda n: not n["active"] and not n["outputs"] and not n["pads"]
                    and active.read_text().strip() == "tty2")
    idle(away["seat"])

    # Release on the other console. Only the return trip uses chvt.
    for code in (e.KEY_F2, e.KEY_LEFTALT, e.KEY_LEFTCTRL):
        key(keyboard, code, False)
    run(["chvt", "1"], check=True, timeout=5)
    wait_for_head(before)
    check_login()
    assert active.read_text().strip() == "tty1"
    idle(seat())
    pair.sync()
    # Seat loss must balance both modifiers without leaking F2.
    released = [(ev["client"], ev["key"], ev["pressed"]) for ev in pair.all("key")]
    assert sorted(released) == sorted(("A", code, False) for code in modifiers), released

    # The basic session drops focus on output loss. Refocus the same client.
    aim(mouse)
    for down in (True, False):
        key(mouse, e.BTN_LEFT, down)
        pair.wait("button", client="A", button=e.BTN_LEFT, pressed=down)
    for code in (e.KEY_F2, e.KEY_A):
        forward(code, True)
        forward(code, False)
    idle(seat())


def exercise(pair, mouse, pad):
    previous = point(pair, pad)
    previous = selection(pair, mouse, pad, previous, pending=True)
    selection(pair, mouse, pad, previous, pending=False)
    recontact(pair, mouse, pad)
    drop(pair, mouse, pad)
    return drag(pair, mouse, pad)


@contextmanager
def devices(*, keys=KEYBOARD):
    with (
        UInput(keys, name="Yambaru Keyboard") as keyboard,
        UInput(MOUSE, name="Yambaru Mouse") as mouse,
    ):
        run(["udevadm", "wait", "--initialized=yes", "--timeout=10",
             keyboard.device.path, mouse.device.path], check=True)
        check_udev(keyboard.device.path, "ID_INPUT_KEYBOARD=1")
        check_udev(mouse.device.path, "ID_INPUT_MOUSE=1")
        yield keyboard, mouse


def main():
    with devices() as (keyboard, mouse):
        with open_pad():
            frame = start()
        snapshot(lambda n: not n["pads"])
        with clients() as pair:
            assert {ev["client"] for ev in pair.all("frame")} == {"A", "B"}
            snapshot(lambda n: presented(n, after=frame))
            focus = controls(pair, mouse)
            with open_pad() as pad:
                original = snapshot(lambda n: n["pads"])
                identity = profile(original)
                before = exercise(pair, mouse, pad)
                # Unplug while B has accepted. No lift or synthetic release.
            snapshot(lambda n: not n["pads"])
            pair.wait("cancelled", client="A")
            settled(pair, before)
            pair.one("cancelled", "A")
            with open_pad() as pad:
                restored = snapshot(lambda n: n["pads"])
                assert profile(restored) != identity
                for field in ("tap_drag", "drag_lock"):
                    assert restored["pads"][0][field] == original["pads"][0][field]
                idle(restored["seat"])
                assert restored["seat"]["focus"] == focus
                pair.sync()
                assert not any(pair.all(name) for name in TRANSFER)
                profiles(pair, mouse, pad, restored["pads"])
                # Exercise keyboard last: do not race disable-while-typing.
                console_switch(pair, keyboard, mouse)
        with open_pad():
            profile(snapshot(lambda n: n["pads"]))
            lifecycle()
            idle(seat())


if __name__ == "__main__":
    main()
