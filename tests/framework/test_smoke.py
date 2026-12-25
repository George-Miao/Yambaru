"""Offline snapshot checks only. Never activate a seat or start a compositor."""

from copy import deepcopy
import unittest

from smoke import PAD, observe


def focused():
    return {
        "active": True,
        "outputs": [{
            "driver": "xe", "connector": "eDP-1", "generation": 3, "presented_frame": 42,
            "signal": {"requested": "sdr", "target": "sdr", "presented": "sdr", "format": "XR24"},
        }],
        "pads": [{
            "id": 8, "name": PAD, "tap_requested": True, "tap": True,
            "native_drag": True, "drag_requested": True, "acceleration": "yambaru",
            "resolution_source": "device", "resolution_x": 24, "speed": 0.1, "fallback_reason": None,
        }],
        "seat": {"focus": 5},
    }


class Trial(unittest.TestCase):
    def test_effective_tap_change_needs_fresh_flip(self):
        old = focused()
        new = deepcopy(old)
        pad = new["pads"][0]
        pad["tap_requested"] = False
        head = new["outputs"][0]
        head["presented_frame"] = 43
        self.assertIsNone(observe(new, False, old))  # Still deferred.
        pad["tap"] = False
        for stale in (None, 41, 42):
            head["presented_frame"] = stale
            self.assertIsNone(observe(new, False, old))
        head["presented_frame"] = 44
        self.assertIs(observe(new, False, old), new)

    def test_wrong_or_replaced_output(self):
        for change in (dict(driver="amdgpu"), dict(connector="DP-1"), dict(generation=4),
                       dict(signal=dict(requested="sdr", target="sdr", presented=None, format=None))):
            state = focused()
            state["outputs"][0].update(presented_frame=43, **change)
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                observe(state, True, focused())

    def test_reject_fallback_or_replaced_pad(self):
        for change in (dict(native_drag=False), dict(resolution_source="override"),
                       dict(acceleration="libinput"), dict(id=9), dict(resolution_x=31)):
            state = focused()
            state["outputs"][0]["presented_frame"] = 43
            state["pads"][0].update(change)
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                observe(state, True, focused())

    def test_new_frame_without_client_focus_is_not_evidence(self):
        old = focused()
        old["seat"]["focus"] = None
        state = deepcopy(old)
        state["outputs"][0]["presented_frame"] = 43
        self.assertIsNone(observe(state, True, old))
        with self.assertRaises(RuntimeError):
            observe(state, True, focused())
