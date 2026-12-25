"""Offline snapshot checks only. Never activate a seat or start a compositor."""

from copy import deepcopy
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from smoke import discover, discover_vkms, initial_wait, observe

DISPLAY = "HDMI-A-2"


def focused():
    return {
        "active": True,
        "outputs": [{
            "driver": "vc4", "connector": DISPLAY, "generation": 3, "presented_frame": 42,
            "width": 1920, "height": 1080, "refresh_mhz": 60000,
            "signal": {"requested": "sdr", "target": "sdr", "presented": "sdr", "format": "XR24"},
        }],
        "pads": [{
            "id": 8, "tap_requested": True, "tap": True,
            "native_drag": True, "drag_requested": True, "acceleration": "yambaru",
            "resolution_source": "device", "resolution_x": 24, "speed": 0.1, "fallback_reason": None,
        }],
        "seat": {"focus": 5},
    }


class Trial(unittest.TestCase):
    def test_vkms_requires_one_connected_virtual_port_and_no_fallback(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            vga = root / "card0-VGA-1"
            vga.mkdir()
            (vga / "status").write_text("connected")
            drm = root / "vkms" / "drm"
            with self.assertRaises(RuntimeError):
                discover_vkms(drm)
            port = drm / "card7" / "card7-Virtual-4"
            port.mkdir(parents=True)
            (port / "status").write_text("connected")
            self.assertEqual(discover_vkms(drm), "Virtual-4")
            (root / port.name).symlink_to(port)
            with self.assertRaises(RuntimeError):
                discover(root)
            (vga / "status").write_text("disconnected")
            with self.assertRaises(RuntimeError):
                discover(root)
            other = drm / "card8" / "card8-Virtual-1"
            other.mkdir(parents=True)
            (other / "status").write_text("connected")
            with self.assertRaises(RuntimeError):
                discover_vkms(drm)
            (port / "status").write_text("disconnected")
            other.rename(other.with_name("card8-HDMI-A-1"))
            with self.assertRaises(RuntimeError):
                discover_vkms(drm)

    def test_vkms_requires_matching_presented_driver_and_connector(self):
        state = focused()
        state["seat"]["focus"] = None
        head = state["outputs"][0]
        head.update(driver="vkms", connector="Virtual-4")
        self.assertIs(observe(state, "Virtual-4", True, vkms=True), state)
        with self.assertRaises(RuntimeError):
            observe(state, "Virtual-4", True)
        with self.assertRaises(RuntimeError):
            observe(state, "Virtual-1", True, vkms=True)
        head["driver"] = "virtio_gpu"
        with self.assertRaises(RuntimeError):
            observe(state, "Virtual-4", True, vkms=True)

    def test_select_only_connected_card(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            for card, device, driver in (("card3", "DP-1", "i915"), ("card5", "HDMI-A-2", "vc4-drm")):
                port = root / (card + "-" + device)
                port.mkdir()
                (port / "status").write_text("connected" if card == "card5" else "disconnected")
                (root / driver).mkdir()
                (root / card / "device").mkdir(parents=True)
                (root / card / "device/driver").symlink_to(root / driver)
            initial = focused()
            initial["seat"]["focus"] = None
            self.assertIs(observe(initial, discover(root), True), initial)
            (root / "card3-DP-1/status").write_text("connected")
            with self.assertRaises(RuntimeError):
                discover(root)

    def test_pre_activation_is_pending_only_before_baseline(self):
        for change in (dict(active=False, outputs=[]), dict(active=False), dict(outputs=[])):
            pending = dict(focused(), **change)
            pending["seat"]["focus"] = None
            with self.subTest(change=change):
                self.assertIsNone(observe(pending, DISPLAY, True))
                with self.assertRaises(RuntimeError):
                    observe(pending, DISPLAY, True, focused())

    def test_required_pad_can_enumerate_after_output_and_flip(self):
        initial = focused()
        initial["seat"]["focus"] = None
        pending = deepcopy(initial)
        pending["pads"] = []
        pending["outputs"][0]["presented_frame"] = None
        self.assertIsNone(observe(pending, DISPLAY, True, require_pad=True))
        pending["outputs"][0]["presented_frame"] = 42
        self.assertIsNone(observe(pending, DISPLAY, True, require_pad=True))
        self.assertIs(observe(initial, DISPLAY, True, require_pad=True), initial)
        with self.assertRaisesRegex(RuntimeError, "touchpad set changed"):
            observe(pending, DISPLAY, True, initial, require_pad=True)

    def test_optional_pad_can_enumerate_before_focus(self):
        old = focused()
        old["seat"]["focus"] = None
        old["pads"] = []
        new = focused()
        new["outputs"][0]["presented_frame"] += 1
        self.assertIs(observe(new, DISPLAY, True, old), new)
        with self.assertRaisesRegex(RuntimeError, "touchpad set changed"):
            observe(new, DISPLAY, True, dict(new, pads=[]))

    def test_display_only_is_explicitly_optional(self):
        old = focused()
        old["pads"] = []
        old["seat"]["focus"] = None
        self.assertEqual(initial_wait(old, True), "required touchpad not detected")
        self.assertIs(observe(old, DISPLAY, True), old)
        new = focused()
        new["pads"] = []
        new["outputs"][0]["presented_frame"] += 1
        self.assertIs(observe(new, DISPLAY, True, old), new)
        with self.assertRaises(RuntimeError):
            observe(new, DISPLAY, True, focused())

    def test_effective_tap_change_needs_fresh_flip(self):
        old = focused()
        new = deepcopy(old)
        pad = new["pads"][0]
        pad["tap_requested"] = False
        head = new["outputs"][0]
        head["presented_frame"] = 43
        self.assertIsNone(observe(new, DISPLAY, False, old))  # Still deferred.
        pad["tap"] = False
        for stale in (None, 41, 42):
            head["presented_frame"] = stale
            self.assertIsNone(observe(new, DISPLAY, False, old))
        head["presented_frame"] = 44
        self.assertIs(observe(new, DISPLAY, False, old), new)

    def test_wrong_or_replaced_output(self):
        for change in (dict(driver="i915"), dict(connector="DP-1"), dict(generation=4), dict(width=0),
                       dict(signal=dict(requested="sdr", target="sdr", presented=None, format=None))):
            state = focused()
            state["outputs"][0].update(presented_frame=43, **change)
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                observe(state, DISPLAY, True, focused())

    def test_reject_fallback_or_replaced_pad(self):
        for change in (dict(native_drag=False), dict(resolution_source="override"),
                       dict(acceleration="libinput"), dict(id=9), dict(resolution_x=None)):
            state = focused()
            state["outputs"][0]["presented_frame"] = 43
            state["pads"][0].update(change)
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                observe(state, DISPLAY, True, focused())

    def test_new_frame_without_client_focus_is_not_evidence(self):
        old = focused()
        old["seat"]["focus"] = None
        state = deepcopy(old)
        state["outputs"][0]["presented_frame"] = 43
        self.assertIsNone(observe(state, DISPLAY, True, old))
        with self.assertRaises(RuntimeError):
            observe(state, DISPLAY, True, focused())
