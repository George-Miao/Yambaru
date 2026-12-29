"""Exercise shell navigation through the disposable guest's native input seat."""

from evdev import ecodes as e

from native import aim, controls, devices, drag, finish_drop, idle, key
from pad import events, observe, open_pad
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


def receipt(after, mode="idle", *, escape_held=False):
    def ready(native):
        if not presented(native, after):
            return False
        workspace = single_head(native)["workspace"]
        return (workspace["mode"] == mode and
                (mode != "switch" or workspace["offset"] <= -96))

    state = snapshot(ready)
    head = single_head(state)
    if mode == "idle":
        assert head["workspace"]["offset"] == 0, head
        if escape_held:
            assert state["seat"]["keys_down"] == 1, state
        else:
            idle(state["seat"])
    return head, state["seat"]


def overview(pair, keyboard, pad, head, initial):
    assert initial["focus"] is not None
    pair.mode("observe")
    pinch_in(pad)
    shown, live = receipt(head["presented_frame"], "overview")
    assert shown["generation"] == head["generation"]
    assert shown["workspace"] == dict(head["workspace"], mode="overview"), shown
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
    restored, held = receipt(shown["presented_frame"], escape_held=True)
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
    return previous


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


def exercise(keyboard, mouse, pad, baseline):
    with clients(gestures=True) as original:
        assert {ev["client"] for ev in original.all("frame")} == {"A", "B"}
        identity = profile(snapshot())
        center_y(mouse)
        aim(mouse)
        client_pinch(original, pad)
        destination = navigate(original, pad, baseline)
        with clients(gestures=True) as pair:
            head, state = transfer(pair, mouse, pad, destination)
            overview(pair, keyboard, pad, head, state)
            assert profile(snapshot()) == identity
            pair.sync()
            assert not pair.gestures, pair.gestures
            original.sync()
            assert not original.gestures, original.gestures
            assert not original.all("keyboard_enter") and not original.all("button")
            assert not original.all("key")
            return head


def main():
    with devices() as (keyboard, mouse), open_pad() as pad:
        start(export=False)
        baseline, _ = receipt(None)
        assert baseline["workspace"]["switches"] == 0
        exercise(keyboard, mouse, pad, baseline)


if __name__ == "__main__":
    main()
