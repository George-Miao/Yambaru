"""Root drives guest devices; observe the pilot-owned seat over Wayland and yam."""

import json
import os
from contextlib import ExitStack
from struct import pack
from subprocess import run
from time import monotonic

from evdev import ecodes as e

from devices import KEYBOARD, MOUSE
from native import controls, idle, key
from navigation import center_y
from pad import open_pad
from panel import (
    COUNTS_PER_PIXEL, PROTOCOL_A, SCREEN, SINGLE_TOUCH, TABLET, contact, device, open_screen,
    open_tablet, pen_report, touch_report,
)
from session import (
    RUNTIME, clients, diagnostic, pilot, presented, reload_profile, seat,
    single_head, snapshot, start,
)


WHEEL = {**MOUSE, e.EV_REL: [*MOUSE[e.EV_REL], e.REL_WHEEL_HI_RES]}
POINTER = "Yambaru USB Mouse"
PROVIDER = RUNTIME / "provider.jsonl"
STANDARD = """
[touchpad]
disable_while_typing = false
natural_scroll = false
[mouse]
natural_scroll = false
left_handed = false
"""
REVERSED = STANDARD + """
[pads."Yambaru Touchpad"]
disable_while_typing = false
natural_scroll = true
[mice."Yambaru USB Mouse"]
natural_scroll = true
left_handed = true
"""
TYPING = REVERSED.replace("disable_while_typing = false", "disable_while_typing = true")
KEYS = """
[keyboard]
layouts = ["us", "de"]
repeat_delay_ms = 350
repeat_rate_hz = 31
[[keyboard.bindings]]
code = 33
trigger = "release"
action = "next-layout"
"""


def internal_keyboard():
    return device(KEYBOARD, "Yambaru Internal Keyboard", e.BUS_I8042,
                  "ID_INPUT_KEYBOARD=1", "ID_INTEGRATION=internal")


def provider_sync():
    offset = PROVIDER.stat().st_size
    run(["sh", "-ec", 'echo sync > "$XDG_RUNTIME_DIR/provider.in"'],
        timeout=5, check=True, **pilot())
    diagnostic(offset, '"event":"synced"', PROVIDER)


def admission(pair):
    diagnostic(0, '"event":"ready"', PROVIDER)
    events = [json.loads(line) for line in PROVIDER.read_text().splitlines()]
    print("provider", events)
    private, = [ev for ev in events if ev["event"] == "input_method_manager"]
    assert private["available"] is True
    assert sorted((ev["client"], ev["available"]) for ev in
                  pair.all("input_method_manager")) == [("A", False), ("B", False)]
    assert {ev["client"] for ev in pair.all("frame")} == {"A", "B"}
    assert sorted((ev["client"], ev["version"]) for ev in pair.all("pointer_version")) == [
        ("A", 9), ("B", 9)]
    assert {(ev["client"], ev["rate"], ev["delay"]) for ev in pair.all("repeat_info")} == {
        ("A", 25, 400), ("B", 25, 400)}
    provider_sync()


def check_contacts(pair, head, sizes, start, moved):
    column, height = head["width"] // 2, head["height"]
    ids = set()
    for index, client in enumerate("AB"):
        events = [ev for ev in pair.events if ev["client"] == client
                  and ev["event"].startswith("touch_") and ev["event"] != "touch_capability"]
        assert [ev["event"] for ev in events] == [
            "touch_down", "touch_frame", "touch_motion", "touch_frame", "touch_up", "touch_frame",
        ], events
        down, motion, up = events[::2]
        assert down["toplevel"] and down["id"] == motion["id"] == up["id"]
        ids.add(down["id"])
        # Each column centers the client's actual framed buffer, including
        # any letterbox. Motion across the seam keeps the original transform.
        w, h = sizes[client]
        scale = min(column / w, height / h)
        tolerance = 1 / (COUNTS_PER_PIXEL * scale) + 1 / 256
        for event, (x, y) in ((down, start[index]), (motion, moved[index])):
            local_x = w / 2 + (x - (index + 0.5) * column) / scale
            local_y = h / 2 + (y - height / 2) / scale
            assert abs(event["x"] - local_x) <= tolerance, (event, local_x)
            assert abs(event["y"] - local_y) <= tolerance, (event, local_y)
    assert len(ids) == 2, ids


def touchscreen(pair, usb):
    def both(name, **fields):
        # Independent sockets can become readable in either order.
        peers = [pair.wait(name, **fields)["client"] for _ in range(2)]
        assert sorted(peers) == ["A", "B"], peers

    pair.send("frame")
    pair.wait("frame", client="A", id=0)
    pair.sync()
    commits = {(ev["client"], ev["id"]): (ev["width"], ev["height"]) for ev in pair.all("commit")}
    sizes = {ev["client"]: commits[ev["client"], ev["id"]] for ev in pair.all("frame") if ev["id"]}
    pair.mode("observe")
    state = snapshot()
    head, before = single_head(state), state["seat"]
    with open_screen(head) as screen:
        both("touch_capability", present=True)
        pair.sync()  # Both wl_seat.get_touch requests must reach the compositor.
        start = ((160, 240), (1120, 480))
        moved = ((800, 432), (480, 288))
        touch_report(screen, *start, tracking=1)
        both("touch_frame")
        touch_report(screen, *moved)
        both("touch_frame")
        touch_report(screen, None, None)
        both("touch_frame")
        pair.sync()
        check_contacts(pair, head, sizes, start, moved)

        # A configured miss cannot fall back to the sole head. Fence the
        # muted stroke with USB key edges on this seat, not a quiet interval.
        profile = f'\n[touchscreens."{SCREEN}"]\n'
        reload_profile(profile + 'output = "Virtual-999"\n')
        offset = len(pair.events)
        touch_report(screen, start[0], tracking=3)
        touch_report(screen, None)
        edges(pair, usb, e.KEY_G)
        pair.sync()
        assert not any(ev["event"].startswith("touch_") for ev in pair.events[offset:])

        reload_profile(profile + f'output = "{head["connector"]}"\n')
        touch_report(screen, start[0], tracking=4)
        pair.wait("touch_down", client="A", toplevel=True)
        pair.wait("touch_frame", client="A")
        # Close the device without ever reporting a lift.
    both("touch_capability", present=False)
    pair.sync()
    lost = [(ev["client"], ev["event"]) for ev in pair.events[offset:]
            if ev["event"] in ("touch_down", "touch_motion", "touch_up", "touch_cancel")]
    assert lost == [("A", "touch_down"), ("A", "touch_cancel")], lost
    after = seat()
    idle(after)
    for field in ("pointer", "motions", "presses", "releases", "focus"):
        assert after[field] == before[field], (field, before, after)
    for name in ("pointer_enter", "pointer_leave", "motion", "relative", "button"):
        assert not pair.all(name), pair.all(name)
    print("devices: two independent touch routes, live mapping and unplug cancellation")
    for protocol_a in (False, True):
        touch_reset(pair, both, protocol_a=protocol_a)


def touch_reset(pair, both, *, protocol_a):
    # Linux releases the touch button in a reset report before it exposes
    # evdev hangup. Keep the node open to prove the marker, not an fd race,
    # distinguishes cancellation from a completed tap.
    name = "Yambaru Protocol A" if protocol_a else "Yambaru Single Touch"
    caps = PROTOCOL_A if protocol_a else SINGLE_TOUCH
    with device(caps, name, e.BUS_USB, "ID_INPUT_TOUCHSCREEN=1",
                input_props=[e.INPUT_PROP_DIRECT]) as screen:
        both("touch_capability", present=True)
        pair.sync()
        offset = len(pair.events)
        contact(screen, True, protocol_a=protocol_a)
        pair.wait("touch_frame", client="A")
        screen.write(e.EV_KEY, e.BTN_TOUCH, 0)
        screen.write(e.EV_SYN, e.SYN_REPORT, 1)
        pair.wait("touch_cancel", client="A")
        contact(screen, True, protocol_a=protocol_a)
        pair.wait("touch_frame", client="A")
        contact(screen, False, protocol_a=protocol_a)
        pair.wait("touch_frame", client="A")
        pair.sync()
        reports = [ev["event"] for ev in pair.events[offset:] if ev["event"].startswith("touch_")]
        assert reports == ["touch_down", "touch_frame", "touch_cancel",
                           "touch_down", "touch_frame", "touch_up", "touch_frame"], reports
    both("touch_capability", present=False)
    print(f"devices: {name} reset cancelled; subsequent tap completed")


def drawing_tablet(pair, usb, mouse, pen, tablet):
    state = snapshot()
    head, before = single_head(state), state["seat"]
    assert before["focus"] is not None
    profile = f'\n[tablets."{TABLET}"]\n'
    pair.mode("observe")

    def report(client, x, event, *, pressure=0, button=False, past_x=None):
        pen_report(pen, x, pressure=pressure, button=button)
        # One SYN_REPORT can produce several tool frames. Match the actual
        # change and read its axes, not the next frame or a previous sample.
        deadline = monotonic() + 8
        frame = {}
        while monotonic() < deadline:
            ev = pair.read(deadline)
            if ev["client"] != client or not ev["event"].startswith("tablet_"):
                continue
            name = ev["event"].removeprefix("tablet_")
            if name != "frame":
                frame[name] = ev
                continue
            sample = frame.get(event)
            if (sample is not None and (past_x is None or sample["x"] > past_x)
                    and (event != "button" or sample["down"] == button)):
                pair.sync()
                return frame
            frame.clear()
        raise TimeoutError((client, event))

    # With no explicit mapping the sole head admits the left column.
    first = report("A", 8192, "in")
    assert pair.one("tablet_in", "A")["toplevel"]
    hover = first["motion"]
    assert hover["client"] == "A" and hover["x"] > 0 and hover["y"] > 0
    assert first["pressure"]["value"] == 0
    report("A", 12288, "motion", past_x=hover["x"])
    tip = report("A", 12288, "down", pressure=2048)
    # libinput subtracts the tip threshold before scaling pressure.
    assert 26000 < tip["pressure"]["value"] < 36000
    barrel = report("A", 12288, "button", pressure=4095, button=True)
    assert barrel["pressure"]["value"] >= 65000
    report("A", 12288, "button", pressure=4095)
    report("A", 12288, "up")
    report("A", None, "out")

    reload_profile(profile + 'output = "Virtual-999"\n')
    offset = len(pair.events)
    pen_report(pen, 8192)
    pen_report(pen, 8192, pressure=2048)
    pen_report(pen)
    edges(pair, usb, e.KEY_G)
    pair.sync()
    assert not any(ev["event"].startswith("tablet_") for ev in pair.events[offset:])

    reload_profile(profile + f'output = "{head["connector"]}"\n')
    report("B", 24576, "in")
    edges(pair, usb, e.KEY_G)
    pair.sync()
    assert not pair.all("keyboard_leave") and not pair.all("keyboard_enter")
    assert seat()["focus"] == before["focus"]

    # Only tip-down transfers the keyboard. The mouse still points at A.
    report("B", 24576, "down", pressure=2048)
    focus = seat()["focus"]
    assert focus is not None and focus != before["focus"]
    edges(pair, usb, e.KEY_G, client="B")
    report("B", 24576, "button", pressure=2048, button=True)
    # No explicit lift or button release before unplug.
    unplug = len(pair.events)
    tablet.close()
    for _ in range(2):
        pair.wait("tablet_removed")
    edges(pair, usb, e.KEY_G, client="B")
    pair.sync()
    pair.one("keyboard_leave", "A")
    pair.one("keyboard_enter", "B")
    assert keys(pair) == [(client, e.KEY_G, down) for client in "AABB" for down in (True, False)]
    assert [ev["client"] for ev in pair.events[unplug:] if ev["event"] == "tablet_up"] == ["B"]
    assert [(ev["client"], ev["down"]) for ev in pair.events[unplug:]
            if ev["event"] == "tablet_button"] == [("B", False)]
    for name in ("tablet_added", "tablet_device_ready", "tablet_tool_added", "tablet_ready",
                 "tablet_tool_removed", "tablet_removed"):
        assert sorted(ev["client"] for ev in pair.all(name)) == ["A", "B"]
    for client in "AB":
        events = [ev for ev in pair.events if ev["client"] == client
                  and ev["event"].startswith("tablet_")]
        names = [ev["event"] for ev in events]
        enter, leave = names.index("tablet_in"), names.index("tablet_out")
        assert names.index("tablet_added") < names.index("tablet_device_ready") < enter
        tool, ready = names.index("tablet_tool_added"), names.index("tablet_ready")
        assert tool < ready < enter
        description = events[tool + 1:ready]
        assert any(ev["event"] == "tablet_type" and ev["kind"] == e.BTN_TOOL_PEN
                   for ev in description)
        assert any(ev["event"] == "tablet_capability" and ev["capability"] == 2
                   for ev in description)  # zwp_tablet_tool_v2.capability.pressure
        assert [name for name in names if name in (
            "tablet_in", "tablet_down", "tablet_up", "tablet_out"
        )] == ["tablet_in", "tablet_down", "tablet_up", "tablet_out"]
        assert [(ev["code"], ev["down"]) for ev in events if ev["event"] == "tablet_button"] == [
            (e.BTN_STYLUS, True), (e.BTN_STYLUS, False)]
        assert events[enter]["toplevel"]
        assert all(enter < i < leave for i, name in enumerate(names)
                   if name in ("tablet_motion", "tablet_pressure", "tablet_button"))
        assert names[leave:] == ["tablet_out", "tablet_frame", "tablet_tool_removed", "tablet_removed"]
    assert not any(ev["event"].startswith(("touch_", "pointer_", "axis"))
                   or ev["event"] in ("motion", "relative", "button")
                   for ev in pair.events)
    after = seat()
    idle(after)
    assert after["focus"] == focus
    for field in ("pointer", "motions", "presses", "releases"):
        assert after[field] == before[field], field

    # Restore A with an ordinary click only after checking for emulation.
    pair.mode("observe")
    click(pair, mouse, e.BTN_LEFT)
    pair.sync()
    pair.one("keyboard_leave", "B")
    pair.one("keyboard_enter", "A")
    restored = seat()
    idle(restored)
    assert restored["focus"] == before["focus"] and restored["pointer"] == before["pointer"]
    print("devices: pen hover, tip focus, pressure, barrel, strict remap and balanced unplug")


def preferences(state, reverse, dwt, *, pending=False):
    pad, = state["pads"]
    mouse, = [m for m in state["mice"] if m["name"] == POINTER]
    for setting, expected in (
        (pad["disable_while_typing"], dwt), (pad["natural_scroll"], reverse),
        (mouse["natural_scroll"], reverse), (mouse["left_handed"], reverse),
    ):
        assert setting["effective"] is expected, setting
        if not pending:
            assert setting["requested"] is expected, setting
    return pad["id"]


def click(pair, mouse, logical):
    for down in (True, False):
        key(mouse, e.BTN_LEFT, down)
        pair.wait("button", client="A", button=logical, pressed=down)
    assert [(ev["button"], ev["pressed"]) for ev in pair.all("button")] == [
        (logical, True), (logical, False)]


def direction(pair, reverse):
    # Pointer v9 attaches direction to the following same-axis value. Stops
    # have no value and must not be used to infer a motion's direction.
    expected = "inverted" if reverse else "identical"
    for axis, metadata in zip(pair.all("axis"), pair.all("axis_relative_direction"), strict=True):
        assert metadata["client"] == axis["client"] == "A"
        assert metadata["axis"] == axis["axis"] == "vertical"
        assert metadata["direction"] == expected and metadata["seq"] < axis["seq"], metadata


def detent(pair, mouse, reverse):
    pair.mode("observe")
    mouse.write(e.EV_REL, e.REL_WHEEL_HI_RES, 120)
    mouse.write(e.EV_REL, e.REL_WHEEL, 1)
    mouse.syn()
    wheel_sample(pair, reverse)


def wheel_sample(pair, reverse=None):
    pair.wait("axis_value120", client="A", axis="vertical")
    pair.sync()
    source = pair.one("axis_source", "A")
    assert source["source"] == "wheel"
    value = pair.one("axis_value120", "A")
    wheel = pair.one("axis", "A")
    frame = pair.one("axis_frame", "A")
    assert max(source["seq"], value["seq"], wheel["seq"]) < frame["seq"]
    assert not pair.all("axis_stop")
    if reverse is None:
        # The kernel may schedule libinput between the two reports. Only a
        # negative detent here proves a queued pre-change sample after up.
        up = pair.one("button", "A")
        assert up["button"] == e.BTN_LEFT and not up["pressed"]
        assert up["seq"] < min(source["seq"], value["seq"], wheel["seq"])
        reverse = value["value120"] > 0
        print("wheel following release:", "post-change" if reverse else "queued pre-change")
    sign = 1 if reverse else -1
    assert value["value120"] == 120 * sign and sign * wheel["value"] > 0
    direction(pair, reverse)


def scroll(pair, mouse, pad, reverse):
    detent(pair, mouse, reverse)

    pair.mode("observe")
    for step in range(15):
        pad.frame(2, y=900 + 32 * step)
    pad.frame(0)
    pair.wait("axis_stop", client="A", axis="vertical")
    pair.sync()
    axes = pair.all("axis")
    sign = -1 if reverse else 1
    assert axes and all(ev["client"] == "A" and ev["axis"] == "vertical"
                        and sign * ev["value"] > 0 for ev in axes), axes
    assert not pair.all("axis_value120")
    direction(pair, reverse)
    assert {ev["source"] for ev in pair.all("axis_source")} == {"finger"}
    stop, = [ev for ev in pair.all("axis_stop") if ev["axis"] == "vertical"]
    assert axes[-1]["seq"] < stop["seq"] < pair.all("axis_frame")[-1]["seq"]
    assert not pair.all("button")
    idle(seat())


def hold_across_reload(pair, mouse, pad):
    reload_profile(STANDARD)
    identity = preferences(snapshot(), False, False)
    scroll(pair, mouse, pad, False)
    pair.mode("observe")
    key(mouse, e.BTN_LEFT, True)
    pair.wait("button", client="A", button=e.BTN_LEFT, pressed=True)
    reload_profile(REVERSED)
    reload_profile(REVERSED + "\n[keyboard]\nrepeat_rate_hz = 101\n", valid=False)
    held = snapshot()
    assert held["seat"]["grabbed"] and held["seat"]["buttons_down"] == 1
    assert preferences(held, False, False, pending=True) == identity
    return identity


def resume(pair, mouse, pad, previous):
    held = snapshot(lambda n: n["pads"])
    assert preferences(held, False, False, pending=True) != previous
    assert held["seat"]["grabbed"] and held["seat"]["buttons_down"] == 1
    # libinput flushes wheels before buttons within one SYN_REPORT. Send two
    # adjacent reports in one write(2), release first, then one detent.
    pair.mode("observe")
    reports = b"".join(pack("@llHHi", 0, 0, kind, code, value) for kind, code, value in (
        (e.EV_KEY, e.BTN_LEFT, 0), (e.EV_SYN, e.SYN_REPORT, 0),
        (e.EV_REL, e.REL_WHEEL_HI_RES, 120), (e.EV_REL, e.REL_WHEEL, 1),
        (e.EV_SYN, e.SYN_REPORT, 0),
    ))
    written = os.write(mouse.fd, reports)
    assert written == len(reports)
    wheel_sample(pair)
    state = snapshot(lambda n: n["pads"][0]["natural_scroll"]["effective"] is True)
    preferences(state, True, False)
    idle(state["seat"])
    scroll(pair, mouse, pad, True)


def stroke(pair, pad, mouse, *, suppressed):
    # Follow every real pad trace with an external mouse move and click on
    # the same libinput seat. Wait for both edges rather than for silence.
    pair.mode("observe")
    before = snapshot()
    tiny = pad.tiny()
    if not suppressed:
        pair.wait("relative", client="A", time_us=tiny[-1])
    mouse.write(e.EV_REL, e.REL_X, 8)
    mouse.syn()
    click(pair, mouse, e.BTN_RIGHT)
    after = snapshot(lambda n: presented(n, single_head(before)["presented_frame"]))
    pair.sync()
    start, end = before["seat"], after["seat"]
    delta = end["pad_motions"] - start["pad_motions"]
    assert (delta == 0 if suppressed else delta > 0), (start, end)
    assert end["motions"] - start["motions"] == delta + 1
    assert len(pair.all("relative")) == delta + 1
    assert end["keys_down"] == start["keys_down"] and end["buttons_down"] == 0
    assert end["focus"] == start["focus"] and not end["grabbed"]
    assert single_head(after)["workspace"] == single_head(before)["workspace"]


def edges(pair, keyboard, code, *, client="A"):
    for down in (True, False):
        key(keyboard, code, down)
        pair.wait("key", client=client, key=code, pressed=down)


def keys(pair):
    return [(ev["client"], ev["key"], ev["pressed"]) for ev in pair.all("key")]


def switch(pair, pad, mouse, internal, usb, field, code):
    expected = {"lid_closed": None, "tablet_mode": None}

    def observe(value):
        expected[field] = value
        state = snapshot(lambda n: n["switches"] == expected)
        assert presented(state)
        idle(state["seat"])

    observe(None)
    with device({e.EV_SW: [code]}, f"Yambaru {field}", e.BUS_HOST,
                "ID_INPUT_SWITCH=1") as sensor:
        observe(False)
        edges(pair, internal, e.KEY_J)
        for on in (True, False, True):
            sensor.write(e.EV_SW, code, int(on))
            sensor.syn()
            observe(on)
            stroke(pair, pad, mouse, suppressed=on)
            keyboard_probe(pair, internal, usb, code, on)
            observe(on)
    # Active sensor removal is not OFF. The pinned libinput explicitly
    # resumes the pad here, but a tablet-paired keyboard is only unpaired.
    observe(None)
    stroke(pair, pad, mouse, suppressed=False)
    keyboard_probe(pair, internal, usb, code, None)
    observe(None)


def keyboard_probe(pair, internal, usb, code, on):
    pair.mode("observe")
    expect_internal = on is False or (code == e.SW_LID and on is None)
    expected = []
    if expect_internal:
        edges(pair, internal, e.KEY_J)
        expected.extend([("A", e.KEY_J, True), ("A", e.KEY_J, False)])
    elif code == e.SW_TABLET_MODE:
        # Don't send an internal key while the lid is closed: it can reopen it.
        key(internal, e.KEY_J, True)
        key(internal, e.KEY_J, False)
    edges(pair, usb, e.KEY_G)
    pair.sync()
    assert keys(pair) == expected + [("A", e.KEY_G, True), ("A", e.KEY_G, False)]


def typing(pair, pad, mouse, keyboard, suppressed):
    key(keyboard, e.KEY_A, True)
    pair.wait("key", client="A", key=e.KEY_A, pressed=True)
    assert seat()["keys_down"] == 1
    stroke(pair, pad, mouse, suppressed=suppressed)
    key(keyboard, e.KEY_A, False)
    pair.wait("key", client="A", key=e.KEY_A, pressed=False)
    idle(seat())


def duplicate_reload(pair, internal, usb):
    pair.mode("observe")
    key(internal, e.KEY_A, True)
    pair.wait("key", client="A", key=e.KEY_A, pressed=True)
    key(usb, e.KEY_A, True)
    # A different key from this same keyboard proves its duplicate arrived.
    edges(pair, usb, e.KEY_B)
    assert seat()["keys_down"] == 1
    # A cancelled release must leave this same binding ready to run.
    cooled = KEYS + "cooldown_ms = 60000\n"
    reload_profile(cooled)
    reload_profile(cooled.replace('"de"', '"not-a-layout"'), valid=False)
    key(internal, e.KEY_A, False)
    edges(pair, internal, e.KEY_C)
    pair.sync()
    assert seat()["keys_down"] == 1 and not pair.all("keymap")
    assert keys(pair) == [("A", e.KEY_A, True), ("A", e.KEY_B, True),
                          ("A", e.KEY_B, False), ("A", e.KEY_C, True),
                          ("A", e.KEY_C, False)]
    key(usb, e.KEY_A, False)
    up = pair.wait("key", client="A", key=e.KEY_A, pressed=False)
    state = snapshot(lambda n: n["keyboard"]["repeat_rate_hz"] == 31)
    assert state["keyboard"]["repeat_delay_ms"] == 350
    assert state["keyboard"]["group"] == 0
    mouse, = [m for m in state["mice"] if m["name"] == POINTER]
    for field in ("natural_scroll", "left_handed"):
        assert mouse[field] == {"requested": None, "effective": False}, mouse
    idle(state["seat"])
    pair.sync()
    assert len(keys(pair)) == 6
    assert {ev["client"] for ev in pair.all("keymap")} == {"A", "B"}
    assert all(ev["seq"] > up["seq"] for ev in pair.all("keymap") if ev["client"] == "A")
    assert {(ev["client"], ev["rate"], ev["delay"]) for ev in pair.all("repeat_info")} == {
        ("A", 31, 350), ("B", 31, 350)}


def kernel_releases(pair, internal, usb):
    # Reproduce the kernel's reset report without ever closing the device.
    # Even after the ordinary release deadline, both sources stay live.
    before = snapshot()
    assert before["keyboard"]["group"] == 0 and before["seat"]["focus"] is not None

    def unchanged(expected):
        state = snapshot(lambda n: n["seat"]["keys_down"] == 0 and n["keyboard"]["settled"])
        pair.sync()
        assert keys(pair) == expected
        assert not pair.all("keyboard_leave")
        assert state["seat"]["focus"] == before["seat"]["focus"]
        assert state["keyboard"]["sources"] == before["keyboard"]["sources"]
        assert state["keyboard"]["group"] == 0
        assert all(ev["group"] == 0 for ev in pair.all("modifiers"))
        idle(state["seat"])

    for duplicate in (False, True):
        pair.mode("observe")
        key(usb, e.KEY_F, True)
        key(usb, e.KEY_D, True)
        pair.wait("key", client="A", key=e.KEY_D, pressed=True)
        assert seat()["keys_down"] == 2
        expected = [("A", e.KEY_D, True)]
        if duplicate:
            key(internal, e.KEY_F, True)
            edges(pair, internal, e.KEY_B)
            expected.extend([("A", e.KEY_B, True), ("A", e.KEY_B, False)])
            assert seat()["keys_down"] == 2

        usb.write(e.EV_KEY, e.KEY_D, 0)
        usb.write(e.EV_KEY, e.KEY_F, 0)
        usb.write(e.EV_SYN, e.SYN_REPORT, 1)
        pair.wait("key", client="A", key=e.KEY_D, pressed=False)
        expected.append(("A", e.KEY_D, False))
        if duplicate:
            # Fence the whole USB report before releasing the surviving F.
            edges(pair, usb, e.KEY_G)
            expected.extend([("A", e.KEY_G, True), ("A", e.KEY_G, False)])
            assert seat()["keys_down"] == 1
            key(internal, e.KEY_F, False)
        unchanged(expected)

    # F alone has no client edge. Witness the next report on the same fd.
    pair.mode("observe")
    key(usb, e.KEY_F, True)
    seat(lambda s: s["keys_down"] == 1)
    usb.write(e.EV_KEY, e.KEY_F, 0)
    usb.write(e.EV_SYN, e.SYN_REPORT, 1)
    edges(pair, usb, e.KEY_G)
    unchanged([("A", e.KEY_G, True), ("A", e.KEY_G, False)])


def hold_duplicates(pair, internal, usb):
    pair.mode("observe")
    # No reset spent the cooldown. Make the first real release prove it
    # before restoring the unthrottled binding for the unplug checks.
    key(internal, e.KEY_F, True)
    seat(lambda s: s["keys_down"] == 1)
    assert snapshot()["keyboard"]["group"] == 0
    key(internal, e.KEY_F, False)
    pair.wait("modifiers", client="A", group=1)
    assert snapshot()["keyboard"]["group"] == 1
    assert not pair.all("key")
    reload_profile(KEYS)
    key(internal, e.KEY_F, True)
    key(internal, e.KEY_A, True)
    key(internal, e.KEY_D, True)
    pair.wait("key", client="A", key=e.KEY_D, pressed=True)
    key(usb, e.KEY_F, True)
    key(usb, e.KEY_A, True)
    edges(pair, usb, e.KEY_B)
    assert seat()["keys_down"] == 3
    return snapshot()["keyboard"]["sources"]


def removed(sources):
    # Key ups can precede DEVICE_REMOVED. Don't use an absent client event
    # or an empty held set as proof that a deferred action was cancelled.
    return snapshot(lambda n: n["keyboard"]["sources"] == sources - 1
                    and n["seat"]["keys_down"] == 0 and n["keyboard"]["settled"])


def revoke(pair, usb, sources):
    # D is unique to the disconnected origin. Its up witnesses teardown in
    # progress while the other two logical keys are still down on USB.
    pair.wait("key", client="A", key=e.KEY_D, pressed=False)
    assert seat()["keys_down"] == 2
    assert snapshot()["keyboard"]["group"] == 1
    key(usb, e.KEY_F, False)
    key(usb, e.KEY_A, False)
    pair.wait("key", client="A", key=e.KEY_A, pressed=False)
    state = removed(sources)
    pair.sync()
    assert keys(pair) == [("A", e.KEY_A, True), ("A", e.KEY_D, True),
                          ("A", e.KEY_B, True), ("A", e.KEY_B, False),
                          ("A", e.KEY_D, False), ("A", e.KEY_A, False)]
    idle(state["seat"])
    assert state["keyboard"]["group"] == 1
    assert all(ev["group"] == 1 for ev in pair.all("modifiers"))


def release_controls(pair, usb, *, adjacent, report=0):
    # Idle needs no further input. In the adjacent case a single physical
    # report must switch layouts before its layout-dependent Y/Z key.
    for before, after in ((1, 0), (0, 1)):
        pair.mode("observe")
        key(usb, e.KEY_F, True)
        seat(lambda s: s["keys_down"] == 1)
        assert snapshot()["keyboard"]["group"] == before
        if adjacent:
            usb.write(e.EV_KEY, e.KEY_F, 0)
            usb.write(e.EV_KEY, e.KEY_Y, 1)
            usb.write(e.EV_SYN, e.SYN_REPORT, report)
        else:
            key(usb, e.KEY_F, False)
        changed = pair.wait("modifiers", client="A", group=after)
        if adjacent:
            down = pair.wait("key", client="A", key=e.KEY_Y, pressed=True)
            assert changed["seq"] < down["seq"]
            key(usb, e.KEY_Y, False)
            pair.wait("key", client="A", key=e.KEY_Y, pressed=False)
        pair.sync()
        expected = [("A", e.KEY_Y, True), ("A", e.KEY_Y, False)] if adjacent else []
        assert keys(pair) == expected
        state = snapshot()
        assert state["keyboard"]["group"] == after and state["keyboard"]["settled"]
        idle(state["seat"])


def full_report(pair, usb):
    # On this key-only device Linux flushes after eight key events with
    # SYN_REPORT 1, even though the writer sends an ordinary syn().
    letters = (e.KEY_Q, e.KEY_W, e.KEY_E, e.KEY_R, e.KEY_A, e.KEY_S, e.KEY_D)
    held = (*letters, e.KEY_F)
    for after in (0, 1):
        pair.mode("observe")
        for code in held:
            key(usb, code, True)
        seat(lambda s: s["keys_down"] == len(held))
        for code in held:
            usb.write(e.EV_KEY, code, 0)
        usb.syn()
        pair.wait("modifiers", client="A", group=after)
        pair.sync()
        assert keys(pair) == [("A", code, pressed) for pressed in (True, False) for code in letters]
        state = snapshot()
        assert state["keyboard"]["group"] == after and state["keyboard"]["settled"]
        idle(state["seat"])


def hold_sole_origin(pair, usb):
    pair.mode("observe")
    key(usb, e.KEY_F, True)
    key(usb, e.KEY_D, True)
    pair.wait("key", client="A", key=e.KEY_D, pressed=True)
    held = snapshot()
    assert held["seat"]["keys_down"] == 2 and held["keyboard"]["group"] == 1
    assert keys(pair) == [("A", e.KEY_D, True)]
    return held["keyboard"]["sources"]


def revoke_sole_origin(pair, sources):
    pair.wait("key", client="A", key=e.KEY_D, pressed=False)
    state = removed(sources)
    pair.sync()
    assert keys(pair) == [("A", e.KEY_D, True), ("A", e.KEY_D, False)]
    assert not pair.all("keyboard_leave")
    assert all(ev["group"] == 1 for ev in pair.all("modifiers"))
    assert state["keyboard"]["group"] == 1
    idle(state["seat"])


def main():
    with ExitStack() as session, ExitStack() as keyboard:
        usb = keyboard.enter_context(device(
            KEYBOARD, "Yambaru USB Keyboard", e.BUS_USB, "ID_INPUT_KEYBOARD=1",
            "ID_INTEGRATION=external",
        ))
        mouse = session.enter_context(device(WHEEL, POINTER, e.BUS_USB, "ID_INPUT_MOUSE=1"))
        # Both keyboards exist before the initial udev enumeration. Keep the
        # clients and replacement pad alive across removal of the origin.
        with internal_keyboard() as internal:
            # Enumerate the pen at startup: its first proximity, not hotplug,
            # is the first client-visible tool event.
            with open_pad() as pad, ExitStack() as tablet:
                pen = tablet.enter_context(open_tablet())
                frame = start(export=False)
                pair = session.enter_context(clients(devices=True))
                admission(pair)
                snapshot(lambda n: presented(n, frame))
                center_y(mouse)
                controls(pair, mouse)
                touchscreen(pair, usb)
                drawing_tablet(pair, usb, mouse, pen, tablet)
                identity = hold_across_reload(pair, mouse, pad)
            snapshot(lambda n: not n["pads"])
            pad = session.enter_context(open_pad())
            resume(pair, mouse, pad, identity)
            switch(pair, pad, mouse, internal, usb, "tablet_mode", e.SW_TABLET_MODE)
        # Replug only the internal keyboard. Its udev init precedes the lid
        # probe, which requires the new keyboard's own positive edges.
        with internal_keyboard() as internal:
            switch(pair, pad, mouse, internal, usb, "lid_closed", e.SW_LID)
            # A held typing key refreshes DWT. Exercise suppression last so
            # the libinput timeout tail cannot mask an unsuppressed control.
            typing(pair, pad, mouse, internal, False)
            reload_profile(TYPING)
            preferences(snapshot(), True, True)
            typing(pair, pad, mouse, usb, False)
            typing(pair, pad, mouse, internal, True)
            duplicate_reload(pair, internal, usb)
            detent(pair, mouse, False)
            pair.mode("observe")
            click(pair, mouse, e.BTN_LEFT)
            kernel_releases(pair, internal, usb)
            sources = hold_duplicates(pair, internal, usb)
        revoke(pair, usb, sources)
        release_controls(pair, usb, adjacent=False)
        release_controls(pair, usb, adjacent=True)
        # A nonzero report with a key press is not a reset.
        release_controls(pair, usb, adjacent=True, report=1)
        full_report(pair, usb)
        sources = hold_sole_origin(pair, usb)
        keyboard.close()
        revoke_sole_origin(pair, sources)
        print("devices: kernel release cancelled; ordinary releases switched layouts")
        provider_sync()
        run(["sh", "-ec", 'echo quit > "$XDG_RUNTIME_DIR/provider.in"'],
            timeout=5, check=True, **pilot())
        idle(seat())


if __name__ == "__main__":
    main()
