"""Offline snapshot checks only. Never activate a seat or start a compositor."""

from copy import deepcopy
import json
import os
from pathlib import Path
import signal
import stat
import subprocess as sp
import sys
from tempfile import TemporaryDirectory
from threading import Timer
from time import monotonic
import tomllib
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import smoke
from smoke import cadence_report, configure, desktop_receipt, discover, discover_vkms, trial_options, wait_reason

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


def desktop(focus):
    native = focused()
    workspace = dict(slot=1, generation=7)
    native["outputs"][0]["workspace"] = dict(workspace, mode="idle", offset=0, switches=0)
    output = dict(slot=0, generation=1)
    space = dict(key=workspace, layout="scroll", subscriptions=[], placements=[])
    head = dict(key=output, connector=DISPLAY, workspaces=[space],
                displayed=dict(workspace=workspace, layout="scroll", overview=False))
    if focus:
        native["outputs"][0]["presented_frame"] += 1
        space["placements"].append(dict(window=dict(slot=0, generation=2), home=True,
                                        displayed=True, controller=True, focused=True))
        head["workspaces"].append(dict(key=dict(slot=2, generation=1), placements=[]))
    else:
        native["seat"]["focus"] = None
    snapshot = dict(type="snapshot", epoch=19, revision=0, native=native)
    event = dict(type="desktop", epoch=19, revision=4 if focus else 2,
                 state=dict(outputs=[head], keyboard=output if focus else None))
    return snapshot, event


class Cadence(unittest.TestCase):
    def setUp(self):
        self.initial = dict(focused()["outputs"][0], scale=1.7, backend="vulkan", refresh_mhz=120000,
                            drm_primary=[226, 3])
        self.head = dict(self.initial, presented_frame=51, fps=20, last_frame_us=50000)
        stats = dict(samples=40, elapsed_us=2000000, median_us=50000, p99_us=51000,
                     missed=40, refresh_ns=8333333)
        self.data = dict(transport="shm", source="wp_presentation", small=stats,
                         full=dict(stats, elapsed_us=2040000, median_us=51000))

    def test_dmabuf_is_only_a_physical_cadence_option(self):
        node = "/dev/dri/renderD128"
        cadence = ["--cadence", "204"]
        dma = ["--dmabuf", node]
        self.assertEqual(trial_options(cadence + dma), (False, False, True, 1.7, Path(node)))
        self.assertEqual(trial_options(cadence + ["--vkms"]), (False, True, True, 1.7, None))
        for args in (dma, ["--desktop"] + dma, cadence + ["--dmabuf", "/dev/dri/card0"],
                     cadence + ["--dmabuf", node + "/"], cadence + ["--dmabuf"],
                     cadence + ["--vkms"] + dma, cadence + dma + ["--vkms"]):
            with self.subTest(args=args), self.assertRaises(RuntimeError):
                trial_options(args)

    def test_profile_has_counter_and_no_shortcuts_or_touchpad_override(self):
        with TemporaryDirectory() as tmp:
            configure(Path(tmp), DISPLAY, None, desktop=True, scale=1.7)
            profile = tomllib.loads((Path(tmp) / "profile.toml").read_text())
            self.assertEqual(profile["keyboard"]["bindings"], [])
            self.assertIs(profile["desktop"]["show_fps"], True)
            self.assertEqual(profile["outputs"][DISPLAY]["scale"], 1.7)
            self.assertNotIn("touchpad", profile)

    def test_slow_cadence_is_evidence_not_failure(self):
        report = cadence_report(json.dumps(self.data), self.initial, self.head, 1.7)
        self.assertIn("120.000Hz", report)
        self.assertIn("small: fps=20.000", report)
        self.assertIn("full: fps=19.608", report)
        self.assertIn("missed=40", report)
        self.assertIn("backend=vulkan", report)
        self.assertIn("transport=shm", report)
        self.assertIn("last_frame_us=50000", report)

    def test_dmabuf_requires_matching_transport_and_physical_vulkan_feedback(self):
        primary = (226, 3)
        dma = dict(self.data, transport="dmabuf")
        report = cadence_report(json.dumps(dma), self.initial, self.head, 1.7, primary)
        self.assertIn("backend=vulkan source=wp_presentation transport=dmabuf", report)
        self.assertEqual(report.splitlines()[-1], "PASS cadence: small and full presented.")
        with self.assertRaisesRegex(RuntimeError, "transport"):
            cadence_report(json.dumps(dma), self.initial, self.head, 1.7)
        for change in (dict(transport="shm"), dict(transport=None), dict(source="wl_callback"),
                       dict(backend="vulkan")):
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                cadence_report(json.dumps(dict(dma, **change)), self.initial, self.head, 1.7, primary)
        for change in (dict(backend="pixman"), dict(driver="vkms")):
            with self.subTest(change=change), self.assertRaisesRegex(RuntimeError, "physical Vulkan"):
                cadence_report(json.dumps(dict(dma, source="wl_callback")), dict(self.initial, **change),
                               dict(self.head, **change), 1.7, primary)

    def test_dmabuf_rejects_namesake_output_on_another_card_or_old_ipc(self):
        data = json.dumps(dict(self.data, transport="dmabuf"))
        for stage in ("initial", "measured"):
            for primary in (None, [226, 5], [226, 3.0], [226, 3, 0]):
                initial, measured = self.initial.copy(), self.head.copy()
                head = initial if stage == "initial" else measured
                if primary is None:
                    del head["drm_primary"]
                else:
                    head["drm_primary"] = primary
                with self.subTest(stage=stage, primary=primary), self.assertRaisesRegex(RuntimeError, "DRM primary"):
                    cadence_report(data, initial, measured, 1.7, (226, 3))

    def test_missing_or_ambiguous_transport_is_not_shm(self):
        duplicate = '{"transport":"dmabuf",' + json.dumps(self.data)[1:]
        del self.data["transport"]
        for data in (duplicate, json.dumps(self.data)):
            with self.subTest(data=data), self.assertRaises(RuntimeError):
                cadence_report(data, self.initial, self.head, 1.7)

    def test_callback_timing_requires_verified_software_scanout(self):
        data = json.dumps(dict(self.data, source="wl_callback"))
        with self.assertRaisesRegex(RuntimeError, "timing source"):
            cadence_report(data, self.initial, self.head, 1.7)
        report = cadence_report(data, dict(self.initial, backend="pixman"), dict(self.head, backend="pixman"), 1.7)
        self.assertIn("source=wl_callback", report)

    def test_newly_focused_window_needs_a_pair_of_flips_after_idle(self):
        before = focused()
        before["seat"]["focus"] = None
        current = focused()
        head = current["outputs"][0]
        head.update(presented_frame=50, fps=None, last_frame_us=None)
        self.assertIn("flip timing", wait_reason(current, DISPLAY, None, before, desktop=True))
        head.update(presented_frame=51, fps=120, last_frame_us=8333)
        self.assertIsNone(wait_reason(current, DISPLAY, None, before, desktop=True))

    def test_completed_client_waits_for_one_late_focused_receipt(self):
        before, baseline = desktop(False)
        current, event = desktop(True)
        current["native"]["outputs"][0].update(presented_frame=148, fps=240, last_frame_us=4167)
        script = """
import sys
print('measured', flush=True)
sys.exit(0 if sys.stdin.buffer.read(1) == b'1' else 1)
"""
        with TemporaryDirectory() as tmp, patch.object(smoke, "active_tty"):
            with smoke.child([sys.executable, "-I", "-B", "-c", script], tmp, {},
                             stdin=sp.PIPE, stdout=sp.PIPE) as panel:
                end = monotonic() + 3
                self.assertEqual(smoke.capture(panel, end, 64, line=True), b"measured\n")
                self.assertIsNone(wait_reason(current["native"], DISPLAY, None, before["native"], desktop=True))
                receipt = desktop_receipt(current, event, desktop_receipt(before, baseline))
                self.assertIsNotNone(receipt.window)
                smoke.acknowledge(panel, end)
                self.assertEqual(panel.returncode, 0)

    def test_cancel_preserves_grace_for_a_running_display_owner(self):
        script = """
import signal, sys
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
print('ready', flush=True)
signal.pause()
"""
        with TemporaryDirectory() as tmp, patch.object(smoke, "active_tty"), patch.object(smoke, "cancelled", False):
            with smoke.child([sys.executable, "-I", "-B", "-c", script], tmp, {},
                             stdout=sp.PIPE, graceful=True) as daemon:
                self.assertEqual(smoke.capture(daemon, monotonic() + 3, 32, line=True), b"ready\n")
                smoke.cancel(signal.SIGTERM, None)
            self.assertEqual(daemon.returncode, 0)

    def test_cancel_reaps_stopped_client_and_removes_private_runtime(self):
        with patch.object(smoke, "active_tty"), patch.object(smoke, "cancelled", False):
            with self.assertRaisesRegex(RuntimeError, "trial interrupted"):
                with TemporaryDirectory(prefix="smoke-") as tmp:
                    command = [sys.executable, "-I", "-B", "-c", "import signal; signal.pause()"]
                    with smoke.child(command, tmp, {}, stdout=sp.PIPE) as panel:
                        panel.send_signal(signal.SIGSTOP)
                        stopped = os.waitid(os.P_PID, panel.pid, os.WSTOPPED | os.WEXITED | os.WNOWAIT)
                        self.assertEqual(stopped.si_code, os.CLD_STOPPED)
                        start = monotonic()
                        timer = Timer(0.05, smoke.cancel, (signal.SIGTERM, None))
                        timer.start()
                        try:
                            smoke.capture(panel, start + 4, 8192, line=True)
                        finally:
                            timer.cancel()
                            timer.join()
            self.assertLess(monotonic() - start, 4)
            self.assertEqual(panel.returncode, -signal.SIGKILL)
            self.assertFalse(Path(tmp).exists())

    def test_oversized_report_is_rejected_without_waiting_for_eof(self):
        command = [sys.executable, "-I", "-B", "-c",
                   "import os, signal; os.write(1, b'x' * 129); signal.pause()"]
        with TemporaryDirectory() as tmp, patch.object(smoke, "active_tty"):
            with smoke.child(command, tmp, {}, stdout=sp.PIPE) as panel:
                with self.assertRaisesRegex(RuntimeError, "excessive"):
                    smoke.capture(panel, monotonic() + 3, 128, line=True)

    def test_unconfirmed_or_changed_output_cannot_qualify(self):
        for change in (dict(scale=1), dict(backend="pixman"), dict(refresh_mhz=60000),
                       dict(fps=0), dict(last_frame_us=0)):
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                cadence_report(json.dumps(self.data), self.initial, dict(self.head, **change), 1.7)
        with self.assertRaisesRegex(RuntimeError, "scale"):
            cadence_report(json.dumps(self.data), self.initial, self.head, 1)

    def test_both_cases_need_complete_intervals_at_native_refresh(self):
        for change in (dict(samples=15, missed=0), dict(refresh_ns=16666666), dict(missed=41),
                       dict(elapsed_us=0), dict(median_us=60000), dict(missed=True)):
            bad = dict(self.data, full=dict(self.data["full"], **change))
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                cadence_report(json.dumps(bad), self.initial, self.head, 1.7)
        del self.data["small"]
        with self.assertRaises(RuntimeError):
            cadence_report(json.dumps(self.data), self.initial, self.head, 1.7)


class DesktopTrial(unittest.TestCase):
    def test_padless_reload_requires_the_installed_keyboard_profile_without_shortcuts(self):
        old = focused()
        old["pads"] = []
        with TemporaryDirectory() as tmp:
            for tap in (True, False, True):
                configure(Path(tmp), DISPLAY, tap, desktop=True)
                profile = tomllib.loads((Path(tmp) / "profile.toml").read_text())
                self.assertEqual(profile["keyboard"]["bindings"], [])
                self.assertNotIn("desktop", profile)
                rate = profile["keyboard"]["repeat_rate_hz"]
                new = deepcopy(old)
                new["outputs"][0]["presented_frame"] += 1
                if "keyboard" in old:
                    self.assertEqual(wait_reason(new, DISPLAY, tap, old, desktop=True),
                                     "keyboard profile not yet applied")
                new["keyboard"] = dict(repeat_rate_hz=rate)
                self.assertIsNone(wait_reason(new, DISPLAY, tap, old, desktop=True))
                old = new

    def test_waits_for_presentation_not_policy_or_seat_focus(self):
        snapshot, event = desktop(False)
        initial = desktop_receipt(snapshot, event)
        self.assertIsNotNone(initial)
        head, = event["state"]["outputs"]
        head["displayed"] = None
        self.assertIsNone(desktop_receipt(snapshot, event))
        snapshot, event = desktop(False)
        del snapshot["native"]["outputs"][0]["workspace"]
        self.assertIsNone(desktop_receipt(snapshot, event))
        snapshot, focused_event = desktop(True)
        self.assertIsNone(desktop_receipt(snapshot, event, initial))
        head, = focused_event["state"]["outputs"]
        owner, = head["workspaces"][0]["placements"]
        for flag in ("displayed", "controller", "focused"):
            owner[flag] = False
            self.assertIsNone(desktop_receipt(snapshot, focused_event, initial))
            owner[flag] = True
        focused_event["revision"] = initial.revision
        with self.assertRaisesRegex(RuntimeError, "stale"):
            desktop_receipt(snapshot, focused_event, initial)

    def test_empty_baseline_and_only_one_fresh_owner(self):
        snapshot, event = desktop(True)
        snapshot["native"]["seat"]["focus"] = None
        with self.assertRaisesRegex(RuntimeError, "initial desktop client"):
            desktop_receipt(snapshot, event)
        initial = desktop_receipt(*desktop(False))
        for index in (0, 1):
            snapshot, event = desktop(True)
            current, tail = event["state"]["outputs"][0]["workspaces"]
            (current, tail)[index]["placements"].append(dict(current["placements"][0]))
            with self.subTest(index=index), self.assertRaises(RuntimeError):
                desktop_receipt(snapshot, event, initial)

    def test_reload_keeps_the_confirmed_head_workspace_and_window(self):
        initial = desktop_receipt(*desktop(False))
        receipt = desktop_receipt(*desktop(True), initial)
        self.assertIsNotNone(receipt.window)
        # The inventory cursor need not advance on another native flip.
        snapshot, event = desktop(True)
        snapshot["native"]["outputs"][0]["presented_frame"] += 1
        self.assertEqual(desktop_receipt(snapshot, event, receipt), receipt)
        for field, change in (
            ("snapshot", dict(epoch=20)), ("event", dict(revision=3)),
            ("state", dict(keyboard=None)), ("state", dict(outputs=[])),
            ("head", dict(connector="DP-1")), ("head", dict(displayed=None)),
            ("output", dict(generation=2)), ("view", dict(overview=True)),
            ("workspace", dict(mode="pan")), ("workspace", dict(offset=1)),
            ("workspace", dict(switches=2)), ("workspace", dict(generation=8)),
            ("space", dict(key=dict(slot=2, generation=7))),
            ("owner", dict(displayed=False)), ("owner", dict(controller=False)),
            ("owner", dict(focused=False)), ("window", dict(generation=3)),
        ):
            snapshot, event = desktop(True)
            head, = event["state"]["outputs"]
            space = head["workspaces"][0]
            owner, = space["placements"]
            fields = dict(snapshot=snapshot, event=event, state=event["state"], head=head,
                          output=head["key"], view=head["displayed"], space=space,
                          workspace=snapshot["native"]["outputs"][0]["workspace"],
                          owner=owner, window=owner["window"])
            fields[field].update(change)
            with self.subTest(field=field, change=change), self.assertRaises(RuntimeError):
                desktop_receipt(snapshot, event, receipt)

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
        self.assertIsNone(wait_reason(state, "Virtual-4", True, vkms=True))
        with self.assertRaises(RuntimeError):
            wait_reason(state, "Virtual-4", True)
        with self.assertRaises(RuntimeError):
            wait_reason(state, "Virtual-1", True, vkms=True)
        head["driver"] = "virtio_gpu"
        with self.assertRaises(RuntimeError):
            wait_reason(state, "Virtual-4", True, vkms=True)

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
            connector, gpu = discover(root)
            self.assertIsNone(gpu)
            self.assertIsNone(wait_reason(initial, connector, True))
            (root / "card3-DP-1/status").write_text("connected")
            with self.assertRaises(RuntimeError):
                discover(root)

    def test_render_device_must_match_both_sysfs_and_the_connected_card(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            port = root / "card3-DP-1"
            port.mkdir()
            (port / "status").write_text("connected")
            for card in ("card3", "card5"):
                (root / card / "device").mkdir(parents=True)
                (root / card / "dev").write_text(f"226:{card[-1]}\n")
            render = root / "dev" / "renderD129"
            render.parent.mkdir()
            render.touch()
            entry = root / render.name
            entry.mkdir()
            (entry / "dev").write_text("226:129\n")
            device = entry / "device"
            device.symlink_to(root / "card3" / "device")
            with self.assertRaisesRegex(RuntimeError, "wrong DRM render node"):
                discover(root, render)
            node = SimpleNamespace(st_mode=stat.S_IFCHR, st_rdev=os.makedev(226, 129))
            with patch.object(Path, "lstat", return_value=node):
                connector, gpu = discover(root, render)
                self.assertEqual((connector, gpu.primary), ("DP-1", (226, 3)))
                gpu.check(connector)
                (entry / "dev").write_text("226:128\n")
                with self.assertRaisesRegex(RuntimeError, "wrong DRM render node"):
                    discover(root, render)
                (entry / "dev").write_text("226:129\n")
                device.unlink()
                device.symlink_to(root / "card5" / "device")
                with self.assertRaisesRegex(RuntimeError, "connected display"):
                    discover(root, render)
                # Even if both sysfs links now agree, the GPU has changed.
                (port / "status").write_text("disconnected")
                other = root / "card5-DP-1"
                other.mkdir()
                (other / "status").write_text("connected")
                with self.assertRaisesRegex(RuntimeError, "changed"):
                    gpu.check(connector)
                (other / "status").write_text("disconnected")
                (port / "status").write_text("connected")
                (root / "card3" / "device").rmdir()
                (root / "card3" / "device").symlink_to(root / "card5" / "device")
                with self.assertRaisesRegex(RuntimeError, "changed"):
                    gpu.check(connector)

    def test_pre_activation_is_pending_only_before_baseline(self):
        for change in (dict(active=False, outputs=[]), dict(active=False), dict(outputs=[])):
            pending = dict(focused(), **change)
            pending["seat"]["focus"] = None
            with self.subTest(change=change):
                expected = "no output detected" if pending["active"] else "seat inactive"
                self.assertEqual(wait_reason(pending, DISPLAY, True), expected)
                with self.assertRaises(RuntimeError):
                    wait_reason(pending, DISPLAY, True, focused())

    def test_required_pad_can_enumerate_after_output_and_flip(self):
        initial = focused()
        initial["seat"]["focus"] = None
        pending = deepcopy(initial)
        pending["pads"] = []
        pending["outputs"][0]["presented_frame"] = None
        self.assertEqual(wait_reason(pending, DISPLAY, True, require_pad=True), "no confirmed flip")
        pending["outputs"][0]["presented_frame"] = 42
        self.assertEqual(wait_reason(pending, DISPLAY, True, require_pad=True),
                         "required touchpad not detected")
        self.assertIsNone(wait_reason(initial, DISPLAY, True, require_pad=True))
        with self.assertRaisesRegex(RuntimeError, "touchpad set changed"):
            wait_reason(pending, DISPLAY, True, initial, require_pad=True)

    def test_optional_pad_can_enumerate_before_focus(self):
        old = focused()
        old["seat"]["focus"] = None
        old["pads"] = []
        new = focused()
        new["outputs"][0]["presented_frame"] += 1
        self.assertIsNone(wait_reason(new, DISPLAY, True, old))
        with self.assertRaisesRegex(RuntimeError, "touchpad set changed"):
            wait_reason(new, DISPLAY, True, dict(new, pads=[]))

    def test_display_only_is_explicitly_optional(self):
        old = focused()
        old["pads"] = []
        old["seat"]["focus"] = None
        self.assertEqual(wait_reason(old, DISPLAY, True, require_pad=True),
                         "required touchpad not detected")
        self.assertIsNone(wait_reason(old, DISPLAY, True))
        new = focused()
        new["pads"] = []
        new["outputs"][0]["presented_frame"] += 1
        self.assertIsNone(wait_reason(new, DISPLAY, True, old))
        with self.assertRaises(RuntimeError):
            wait_reason(new, DISPLAY, True, focused())

    def test_effective_tap_change_needs_fresh_flip(self):
        old = focused()
        new = deepcopy(old)
        pad = new["pads"][0]
        pad["tap_requested"] = False
        head = new["outputs"][0]
        head["presented_frame"] = 43
        self.assertEqual(wait_reason(new, DISPLAY, False, old), "effective tap setting not yet applied")
        pad["tap"] = False
        for stale in (None, 0, 41, 42):
            head["presented_frame"] = stale
            expected = "presented frame did not advance" if stale else "no confirmed flip"
            self.assertEqual(wait_reason(new, DISPLAY, False, old), expected)
        head["presented_frame"] = 44
        self.assertIsNone(wait_reason(new, DISPLAY, False, old))

    def test_stalled_flip_does_not_hide_a_pending_tap_change(self):
        old = focused()
        new = deepcopy(old)
        self.assertEqual(wait_reason(new, DISPLAY, False, old),
                         "presented frame did not advance; requested tap setting not applied")
        new["pads"][0]["tap_requested"] = False
        self.assertEqual(wait_reason(new, DISPLAY, False, old),
                         "presented frame did not advance; effective tap setting not yet applied")

    def test_request_must_reach_every_pad_before_effective_tap_can_settle(self):
        old = focused()
        old["pads"].append(dict(old["pads"][0], id=9))
        new = deepcopy(old)
        new["outputs"][0]["presented_frame"] += 1
        first, second = new["pads"]
        first["tap_requested"] = False
        self.assertEqual(wait_reason(new, DISPLAY, False, old), "requested tap setting not applied")
        second.update(tap_requested=False, tap=False)
        self.assertEqual(wait_reason(new, DISPLAY, False, old), "effective tap setting not yet applied")
        first["tap"] = False
        self.assertIsNone(wait_reason(new, DISPLAY, False, old))

    def test_restoring_tap_distinguishes_request_from_effective_value(self):
        old = focused()
        old["pads"][0].update(tap_requested=False, tap=False)
        new = deepcopy(old)
        new["outputs"][0]["presented_frame"] += 1
        self.assertEqual(wait_reason(new, DISPLAY, True, old), "requested tap setting not applied")
        new["pads"][0]["tap_requested"] = True
        self.assertEqual(wait_reason(new, DISPLAY, True, old), "effective tap setting not yet applied")
        new["pads"][0]["tap"] = True
        self.assertIsNone(wait_reason(new, DISPLAY, True, old))

    def test_wrong_or_replaced_output(self):
        for change in (dict(driver="i915"), dict(connector="DP-1"), dict(generation=4), dict(width=0),
                       dict(signal=dict(requested="sdr", target="sdr", presented=None, format=None))):
            state = focused()
            state["outputs"][0].update(presented_frame=43, **change)
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                wait_reason(state, DISPLAY, True, focused())

    def test_reject_fallback_or_replaced_pad(self):
        for change in (dict(native_drag=False), dict(resolution_source="override"),
                       dict(acceleration="libinput"), dict(id=9), dict(resolution_x=None)):
            state = focused()
            state["outputs"][0]["presented_frame"] = 43
            state["pads"][0].update(change)
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                wait_reason(state, DISPLAY, True, focused())

    def test_new_frame_without_client_focus_is_not_evidence(self):
        old = focused()
        old["seat"]["focus"] = None
        state = deepcopy(old)
        state["outputs"][0]["presented_frame"] = 43
        self.assertEqual(wait_reason(state, DISPLAY, True, old), "waiting for client focus")
        with self.assertRaisesRegex(RuntimeError, "lost client focus"):
            wait_reason(state, DISPLAY, True, focused())
