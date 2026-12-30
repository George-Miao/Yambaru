"""Exercise shell navigation through the disposable guest's native input seat."""

from evdev import ecodes as e

from devices import KEYBOARD
from native import aim, controls, devices, drag, finish_drop, idle, key
from pad import events, observe, open_pad
from panel import open_screen, touch_report
from session import clients, presented, profile, seat, single_head, snapshot, start


def spread(pad):
    # Two fingers move apart about a fixed centre. No cursor translation.
    pad.frame(2)
    for step in range(1, 15):
        pad.frame(2, dx=-18, spacing=340 + 36 * step)
    pad.frame(0)


def client_pinch(pair, pad):
    pair.sync()
    assert pair.all("pointer_enter")[-1]["client"] == "A"
    assert not pair.gestures, pair.gestures
    spread(pad)
    pair.wait("gesture", kind="pinch", phase="end", client="A")
    pair.sync()
    first, *updates, last = pair.gestures
    assert all(ev["kind"] == "pinch" and ev["client"] == "A" for ev in pair.gestures)
    assert first["phase"] == "begin" and first["fingers"] == 2, first
    assert all(ev["phase"] == "update" for ev in updates)
    assert updates and updates[-1]["scale"] > 1, updates
    assert last["phase"] == "end" and not last["cancelled"], last
    assert seat()["last_gesture"] == {
        "kind": "pinch", "fingers": 2, "route": "client", "state": "ended",
    }
    pair.gestures.clear()


def pinch_in(pad):
    # All four move inward with fixed centroid and distinct tracking IDs.
    pad.frame(4, spacing=480)
    for step in range(1, 17):
        pad.frame(4, dx=24, spacing=480 - 16 * step)
    pad.frame(0)


def swipe_up(pad):
    # Four parallel contacts, 18 steps of 34 counts at 31 counts/mm.
    return [pad.frame(4, y=1500 - 34 * i) for i in range(19)]


def interrupt(pad):
    # Lift one finger, holding the others through libinput's count debounce.
    # One count of jitter keeps each SYN_REPORT distinct without a new drag.
    for i in range(28):
        pad.frame(3, y=888 - i % 2)
    pad.frame(0)


def check_trace(trace, first, second, lift):
    # A second libinput context on the same node independently witnesses the
    # cancellation. Unlike the begin/end frames, its debounce is timer-driven.
    edges = [row for row in trace if row[0] != "swipe"]
    assert [row[0] for row in edges] == ["begin", "cancel", "begin", "end"], trace
    assert all(row[2] == "4" for row in trace), trace
    assert int(edges[0][1]) in first and int(edges[2][1]) in second, edges
    assert first[-1] < int(edges[1][1]) < second[0], edges
    assert int(edges[3][1]) == lift, edges
    for stroke in (first, second):
        updates = [row for row in trace if row[0] == "swipe" and int(row[1]) in stroke]
        assert all(float(row[3]) == 0 for row in updates), updates
        assert sum(float(row[4]) for row in updates) <= -96, updates


def identity(workspace):
    return workspace["slot"], workspace["generation"]


def receipt(after, mode="idle", *, key_held=False, number=None):
    def ready(native):
        if not presented(native, after):
            return False
        workspace = single_head(native)["workspace"]
        return (workspace["mode"] == mode and
                (number is None or workspace.get("overview_number") == number) and
                (not key_held or native["seat"]["keys_down"] == 1) and
                (mode != "switch" or workspace["offset"] <= -96))

    state = snapshot(ready)
    head = single_head(state)
    if mode == "idle":
        assert head["workspace"]["offset"] == 0, head
        if not key_held:
            idle(state["seat"])
    return head, state["seat"]


def overview(pair, keyboard, pad, head, initial):
    assert initial["focus"] is not None
    pair.mode("observe")
    pinch_in(pad)
    shown, live = receipt(head["presented_frame"], "overview", number=2)
    assert shown["generation"] == head["generation"]
    assert shown["workspace"] == dict(head["workspace"], mode="overview", overview_number=2), shown
    assert live["focus"] == initial["focus"]
    # The preview may already have presented before the last lift was read.
    finished = seat(lambda s: s["last_gesture"]["state"] != "active")
    assert finished["last_gesture"] == {
        "kind": "pinch", "fingers": 4, "route": "navigation", "state": "ended",
    }
    idle(live)
    pair.sync()
    assert not pair.gestures, pair.gestures

    # Keep Escape physically held until the dismissal has reached scanout.
    # No further touchpad input is needed after this keyboard check.
    key(keyboard, e.KEY_ESC, True)
    restored, held = receipt(shown["presented_frame"], key_held=True)
    assert restored["generation"] == head["generation"]
    assert restored["workspace"] == head["workspace"], restored
    assert held["focus"] == initial["focus"]
    key(keyboard, e.KEY_ESC, False)
    released = seat(lambda s: s["keys_down"] == 0)
    idle(released)
    assert released["focus"] == initial["focus"]
    pair.sync()
    assert not pair.all("key") and not pair.all("keyboard_leave")
    assert not pair.gestures, pair.gestures
    final = single_head(snapshot())
    assert final["generation"] == head["generation"]
    assert final["workspace"] == head["workspace"], final
    return final


def navigate(pair, pad, baseline):
    head, initial = receipt(baseline["presented_frame"])
    origin = head["workspace"]
    # Pruning a closed terminal can already have replaced a workspace on
    # this head. Opening the pair must not count as another switch.
    assert head["generation"] == baseline["generation"]
    assert origin == baseline["workspace"] and initial["focus"] is not None
    pair.mode("observe")
    strokes = []
    previous = head
    with observe("stock", pad, "on") as witness:
        for count in (1, 2):
            strokes.append(swipe_up(pad))
            tracking, live = receipt(previous["presented_frame"], "switch")
            assert tracking["generation"] == head["generation"]
            assert identity(tracking["workspace"]) == identity(origin)
            assert tracking["workspace"]["switches"] == origin["switches"]
            assert live["focus"] == initial["focus"]
            assert live["swipes_4"] == initial["swipes_4"] + count, live
            assert live["last_gesture"] == {
                "kind": "swipe", "fingers": 4, "route": "navigation", "state": "active",
            }
            if count == 1:
                interrupt(pad)
            else:
                lift = pad.frame(0)
            previous, settled = receipt(tracking["presented_frame"])
            assert previous["generation"] == head["generation"]
            for field in ("presses", "releases", "swipes_3", "pad_motions"):
                assert settled[field] == initial[field], settled
            assert settled["swipes_4"] == live["swipes_4"]
            assert settled["last_gesture"] == dict(
                live["last_gesture"], state="cancelled" if count == 1 else "ended"
            )
            pair.sync()
            assert not pair.gestures, pair.gestures
            assert not pair.all("button") and not pair.all("relative")
            if count == 1:
                assert previous["workspace"] == origin, previous
                assert settled["focus"] == initial["focus"]
                assert not pair.all("keyboard_leave")
        check_trace(events(witness), *strokes, lift)
        print("navigation: client pinch and active, cancelled and ended gesture reports matched")
    destination = previous["workspace"]
    assert identity(destination) != identity(origin)
    assert destination["switches"] == origin["switches"] + 1
    assert settled["focus"] is None, settled
    pair.one("keyboard_leave", "B")
    return previous, initial["focus"]


def center_y(mouse):
    # A 400x320 buffer fitted into half the output may have a letterbox.
    # Aim using the measured pointer, not an assumed mouse acceleration.
    state = seat()
    for _ in range(32):
        y = state["pointer"][1]
        if 150 <= y <= 290:
            return
        mouse.write(e.EV_REL, e.REL_Y, 24 if y < 150 else -24)
        mouse.syn()
        state = seat(lambda s: s["motions"] > state["motions"])
    raise AssertionError(state)


def transfer(pair, mouse, pad, destination):
    # These are new clients on the formerly empty tail. Do not close the
    # originals: pruning the origin must not be mistaken for a switch.
    assert {ev["client"] for ev in pair.all("frame")} == {"A", "B"}
    mounted, focus = receipt(destination["presented_frame"])
    assert mounted["workspace"] == destination["workspace"]
    assert focus["focus"] is not None
    center_y(mouse)
    controls(pair, mouse)
    client_pinch(pair, pad)
    before = drag(pair, mouse, pad, column=mounted["width"] // 2)
    # Use B's actual content coordinates across Fit, not the output X.
    last = next(ev for ev in reversed(pair.events)
                if ev["event"] in ("drag_motion", "drag_enter"))
    assert last["client"] == "B"
    finish_drop(pair, pad, before, last["x"])

    # Require another published frame after the balanced URI transfer.
    # A real click on B changes keyboard focus and triggers a configure.
    frame = single_head(snapshot())["presented_frame"]
    for down in (True, False):
        key(mouse, e.BTN_LEFT, down)
        pair.wait("button", client="B", button=e.BTN_LEFT, pressed=down)
    pair.sync()
    pair.one("keyboard_enter", "B")
    final, state = receipt(frame)
    assert final["generation"] == mounted["generation"] == destination["generation"]
    assert final["workspace"] == destination["workspace"], final
    assert state["focus"] is not None and state["focus"] != before["focus"]
    assert state["swipes_4"] == focus["swipes_4"]
    return final, state


def preview(head, after, focus, number, *, held=False):
    shown, live = receipt(after["presented_frame"], "overview", key_held=held, number=number)
    assert shown["generation"] == head["generation"]
    assert shown["workspace"] == dict(head["workspace"], mode="overview", overview_number=number), shown
    assert live["focus"] == focus, live
    return shown


def open_overview(keyboard, head, source, target, number):
    leaving, current, old_focus = source
    entering, _, new_focus = target
    assert identity(head["workspace"]) == identity(current)
    assert old_focus != new_focus
    leaving.events.clear()
    entering.events.clear()
    for code in (e.KEY_LEFTMETA, e.KEY_O):
        key(keyboard, code, True)
    for code in (e.KEY_O, e.KEY_LEFTMETA):
        key(keyboard, code, False)
    leaving.wait("key", client="B", key=e.KEY_LEFTMETA, pressed=False)
    return preview(head, head, old_focus, number)


def jump(keyboard, head, source, target, digit, *arrows):
    leaving, _, old_focus = source
    entering, destination, new_focus = target
    number = 2 if digit == e.KEY_1 else 1
    shown = open_overview(keyboard, head, source, target, number)
    for arrow in arrows:
        key(keyboard, arrow, True)
        number += 1 if arrow == e.KEY_DOWN else -1
        shown = preview(head, shown, old_focus, number, held=True)
        key(keyboard, arrow, False)
        idle(seat(lambda s: s["keys_down"] == 0))
    leaving.sync()
    entering.sync()
    assert not leaving.all("keyboard_leave") and not entering.all("keyboard_enter")

    # Hold the label through the flip and release it on the new owner.
    key(keyboard, digit, True)
    changed, held = receipt(shown["presented_frame"], key_held=True)
    assert changed["generation"] == head["generation"]
    switches = head["workspace"]["switches"] + 1
    assert changed["workspace"] == dict(destination, switches=switches), changed
    assert held["focus"] == new_focus, held
    key(keyboard, digit, False)
    released = seat(lambda s: s["keys_down"] == 0)
    idle(released)
    assert released["focus"] == new_focus, released
    leaving.sync()
    entering.sync()
    leaving.one("keyboard_leave", "B")
    entering.one("keyboard_enter", "B")
    assert not entering.all("enter_key"), entering.events
    assert not leaving.all("keyboard_enter") and not entering.all("keyboard_leave")
    assert [(ev["client"], ev["key"], ev["pressed"]) for ev in leaving.all("key")] == [
        ("B", e.KEY_LEFTMETA, True), ("B", e.KEY_LEFTMETA, False),
    ]
    assert not entering.all("key"), entering.events
    return changed


def touch_jump(keyboard, mouse, head, target):
    # The gesture-only probes do not report wl_touch. Map a device probe
    # on the source workspace and wait for both get_touch requests.
    entering, destination, new_focus = target
    with clients(devices=True) as leaving, open_screen(head) as screen:
        peers = [leaving.wait("touch_capability", present=True)["client"] for _ in range(2)]
        assert sorted(peers) == ["A", "B"], peers
        leaving.sync()
        ready, live = receipt(head["presented_frame"])
        assert ready["workspace"] == head["workspace"]
        owner = live["focus"]
        assert owner is not None
        source = leaving, ready["workspace"], owner
        shown = open_overview(keyboard, ready, source, target, 1)

        # Move the centroid one step upward. Both fingers finish inside
        # the new centered card, so a trailing lift would be a real hit.
        x, y = head["width"] // 2, head["height"] // 2
        touch_report(screen, (x - 64, y + 64), (x + 64, y + 64), tracking=1)
        for dy in (48, 32, 16, 0):
            touch_report(screen, (x - 64, y + dy), (x + 64, y + dy))
        shown = preview(ready, shown, owner, 2)

        def still_browsing(after):
            # Fence silent touch reports with a later seat event. One flip
            # might already be queued, so require another cursor redraw.
            motions = seat()["motions"]
            for dx in (-8, 8):
                mouse.write(e.EV_REL, e.REL_X, dx)
                mouse.syn()
                motions = seat(lambda s: s["motions"] > motions)["motions"]
                after = preview(ready, after, owner, 2)
            return after

        touch_report(screen, (x - 64, y), None)
        touch_report(screen, None)
        shown = still_browsing(shown)
        touch_report(screen, (x + 64, y), tracking=3)
        shown = still_browsing(shown)
        leaving.sync()
        entering.sync()
        assert not leaving.all("keyboard_leave") and not entering.all("keyboard_enter")

        touch_report(screen, None)
        changed, activated = receipt(shown["presented_frame"])
        assert changed["generation"] == head["generation"]
        switches = head["workspace"]["switches"] + 1
        assert changed["workspace"] == dict(destination, switches=switches), changed
        assert activated["focus"] == new_focus, activated
        leaving.sync()
        entering.sync()
        leaving.one("keyboard_leave", "B")
        entering.one("keyboard_enter", "B")
        assert not any(ev["event"].startswith("touch_") for ev in leaving.events), leaving.events
        print("navigation: touchscreen browsed to 2 and confirmed on lift", identity(destination))
        return changed


def exercise(keyboard, mouse, pad, baseline, *, touchscreen=False):
    with clients(gestures=True) as original:
        assert {ev["client"] for ev in original.all("frame")} == {"A", "B"}
        pad_id = profile(snapshot())
        center_y(mouse)
        aim(mouse)
        client_pinch(original, pad)
        destination, first_focus = navigate(original, pad, baseline)
        with clients(gestures=True) as pair:
            head, state = transfer(pair, mouse, pad, destination)
            head = overview(pair, keyboard, pad, head, state)
            assert profile(snapshot()) == pad_id
            pair.sync()
            assert not pair.gestures, pair.gestures
            original.sync()
            assert not original.gestures, original.gestures
            assert not original.all("keyboard_enter") and not original.all("button")
            assert not original.all("key")

            # The pair populated the tail reached by the swipe. Slots can
            # be recycled, so match each label to its actual prior receipt.
            first = original, baseline["workspace"], first_focus
            second = pair, head["workspace"], state["focus"]
            back = jump(keyboard, head, second, first, e.KEY_1)
            final = jump(keyboard, back, first, second, e.KEY_KP2, e.KEY_DOWN, e.KEY_UP)
            print("navigation: numbered overview restored both workspaces",
                  identity(back["workspace"]), identity(final["workspace"]))
            if touchscreen:
                back = jump(keyboard, final, second, first, e.KEY_1)
                final = touch_jump(keyboard, mouse, back, second)
            return final


def main():
    keys = {e.EV_KEY: [*KEYBOARD[e.EV_KEY], e.KEY_LEFTMETA, e.KEY_UP, e.KEY_DOWN]}
    with devices(keys=keys) as (keyboard, mouse), open_pad() as pad:
        start(export=False)
        baseline, _ = receipt(None)
        assert baseline["workspace"]["switches"] == 0
        exercise(keyboard, mouse, pad, baseline, touchscreen=True)


if __name__ == "__main__":
    main()
