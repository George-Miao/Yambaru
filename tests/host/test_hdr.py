"""Synthetic independent readings, never a hardware result."""

import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

import hdr


def samples(values):
    return [[v, v, v] for v in values]


def analyzer(role, *, bpc=10, limited=False):
    is_hdr = role == "hdr"
    maximum = 1023 if is_hdr else 255
    low, high = (0, (1 << bpc) - 1)
    if limited:
        low, high = 16 << (bpc - 8), 235 << (bpc - 8)
    ramp = [0, 520, 594, 616, 636, 668, 712, 769] if is_hdr else [0, 187, 255, 255, 255, 255, 255, 255]
    rgb = samples(round(low + (high - low) * v / maximum) for v in ramp)
    return dict(connector="DP-1" if is_hdr else "HDMI-A-1", timing=[1920, 1080, 60000],
                bpc=bpc, range="limited" if limited else "full", encoding="rgb",
                colorimetry="bt2020-rgb" if is_hdr else "default",
                eotf="st2084" if is_hdr else "sdr", metadata="type1" if is_hdr else "none",
                white=samples([rgb[2][0]] * 3), ramp=rgb)


def output(role, frame):
    is_hdr = role == "hdr"
    code = "pq" if is_hdr else "sdr"
    signal = dict(requested=role, target=code, presented=code, format="XR30" if is_hdr else "XR24",
                  settled=True, link_bpc=None, fallback_reason=None, errno=None,
                  sdr_white_nits=203, peak_nits=2000 if is_hdr else None)
    return dict(driver="amdgpu", drm_primary=[226, 1], backend="vulkan", generation=8 if is_hdr else 3,
                connector="DP-1" if is_hdr else "HDMI-A-1", width=1920, height=1080, refresh_mhz=60000,
                scale=1.0, rotation=0, temperature_kelvin=6500, icc_configured=False, presented_frame=frame,
                vrr=dict(active=False, pending=False), direct_scanout=dict(active=False), signal=signal)


class Readings(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name)
        self.links = {"hdr": analyzer("hdr")}
        self.record()

    def record(self, *, peak=2000):
        for index, phase in enumerate(("editor", "mixed", "restored")):
            heads = [output(role, 17 + index * 3 + i) for i, role in enumerate(self.links)]
            heads[0]["signal"]["peak_nits"] = peak
            for side in ("before", "after"):
                reply = dict(type="snapshot", epoch=7, native=dict(active=True, outputs=heads))
                (self.folder / f"{phase}-{side}.json").write_text(json.dumps(reply))
                heads.reverse()

    def save(self):
        with (self.folder / "readings.toml").open("w") as stream:
            for role, link in self.links.items():
                print(f"[{role}]", file=stream)
                for key, value in link.items():
                    print(f"{key} = {json.dumps(value)}", file=stream)

    def rejected(self, reason):
        self.save()
        with self.assertRaisesRegex(ValueError, reason):
            hdr.check(self.folder)

    def test_solo_then_mixed_including_limited_range_and_connector_reordering(self):
        self.save()
        self.assertEqual(hdr.check(self.folder), 1)
        self.links = {"hdr": analyzer("hdr", bpc=12, limited=True), "sdr": analyzer("sdr", bpc=8)}
        self.links["hdr"]["white"][1][0] += 1
        self.record()
        self.save()
        self.assertEqual(hdr.check(self.folder), 2)
        self.links["sdr"]["metadata"] = "type1"
        self.rejected("sdr: incorrect link")
        del self.links["sdr"]
        self.rejected("connector")

    def test_full_range_six_bit_sdr_is_not_a_six_bit_hdr_link(self):
        self.links["sdr"] = analyzer("sdr", bpc=6)
        self.record()
        self.save()
        self.assertEqual(hdr.check(self.folder), 2)
        self.links["sdr"]["range"] = "limited"
        self.rejected("limited RGB")
        self.links["hdr"] = analyzer("hdr", bpc=6)
        self.rejected("hdr: invalid measured RGB depth")

    def test_framebuffer_cannot_substitute_for_link_measurement(self):
        for key, value, error in [("bpc", 8, "depth"), ("bpc", 10.0, "depth"),
                                  ("encoding", "ycbcr444", "encoding"), ("eotf", "hlg", "EOTF"),
                                  ("metadata", "none", "metadata"), ("colorimetry", "default", "colorimetry"),
                                  ("timing", [1920, 1080, 59940], "timing")]:
            with self.subTest(key=key, value=value):
                self.links["hdr"] = analyzer("hdr") | {key: value}
                self.rejected(error)

    def test_brackets_require_the_same_confirmed_frame_and_a_new_frame_for_each_phase(self):
        path = self.folder / "mixed-after.json"
        original = path.read_text()
        for section, key, value, error in [
            ("root", "epoch", 8, "route"), ("state", "active", False, "active"),
            ("state", "lock", "covering", "unlocked"), ("head", "driver", "vkms", "physical"),
            ("head", "generation", 9, "route"), ("head", "drm_primary", [226, 2], "route"),
            ("head", "presented_frame", 21, "frame"), ("head", "presented_frame", None, "flip"),
            ("head", "rotation", 90, "unrotated"), ("head", "temperature_kelvin", 3000, "neutral"),
            ("head", "icc_configured", True, "neutral"),
            ("signal", "presented", "sdr", "settled"), ("signal", "format", "XR24", "settled"),
            ("signal", "settled", False, "settled"), ("signal", "fallback_reason", "test", "settled"),
            ("signal", "sdr_white_nits", 400, "settled"), ("signal", "link_bpc", 8, "link"),
        ]:
            with self.subTest(key=key, value=value):
                reply = json.loads(original)
                native = reply["native"]
                head = native["outputs"][0]
                sections = dict(root=reply, state=native, head=head, signal=head["signal"])
                sections[section][key] = value
                path.write_text(json.dumps(reply))
                self.rejected(error)
        for side in ("before", "after"):
            (self.folder / f"mixed-{side}.json").write_text((self.folder / f"editor-{side}.json").read_text())
        self.rejected("fresh presentation")

    def test_reacquired_sdr_peer_does_not_count_as_the_original_display(self):
        self.links["sdr"] = analyzer("sdr", bpc=8)
        self.record()
        for side in ("before", "after"):
            path = self.folder / f"restored-{side}.json"
            report = json.loads(path.read_text())
            head, = (h for h in report["native"]["outputs"] if h["connector"] == "HDMI-A-1")
            head["generation"] += 1
            path.write_text(json.dumps(report))
        self.rejected("sdr route")

    def test_bad_samples_and_highlights_hidden_by_a_clipped_shoulder(self):
        self.links["hdr"]["white"][2][1] += 2
        self.rejected("editor white changed")
        self.links["hdr"] = analyzer("hdr")
        self.links["hdr"]["ramp"][2][0] = True
        self.rejected("RGB triplets")
        self.links["hdr"] = analyzer("hdr")
        for peak in (254, 300):
            self.record(peak=peak)
            self.rejected("two distinct highlight patches")
        self.record(peak=400)
        ramp = samples([0, 520, 594, 616, 636, 663, 667, 667])
        self.links["hdr"]["ramp"] = ramp
        self.save()
        self.assertEqual(hdr.check(self.folder), 1)
        ramp[4] = ramp[3]
        self.rejected("300-nit")
        ramp.pop()
        self.rejected("eight ramp")

    def command(self):
        return subprocess.run([sys.executable, "-I", "-B", hdr.__file__, self.folder],
                              capture_output=True, text=True, timeout=5)

    def test_cli_rejects_a_missing_instrument_reading_without_echoing_the_snapshot(self):
        self.save()
        accepted = self.command()
        self.assertEqual(accepted.returncode, 0, accepted.stderr)
        self.assertIn("one HDR display", accepted.stdout)
        del self.links["hdr"]["bpc"]
        self.save()
        result = self.command()
        self.assertEqual(result.returncode, 1)
        self.assertIn("bpc", result.stderr)
        self.assertNotIn("drm_primary", result.stderr)
        self.assertNotIn("Traceback", result.stderr)

    def test_ambiguous_or_unbounded_snapshots_are_not_measurements(self):
        self.save()
        path = self.folder / "editor-before.json"
        report = path.read_text()
        # A decoder with an iterative array parser can reach the root
        # object check instead of hitting a recursion limit.
        for data, error in [(report.replace('"active": true', '"active": false, "active": true'), "duplicate"),
                            ("[" * 5000 + "]" * 5000, "excessive nesting|expected a snapshot object"),
                            (report + " " * (1 << 20), "1 MiB")]:
            with self.subTest(error=error):
                path.write_text(data)
                result = self.command()
                self.assertEqual(result.returncode, 1)
                self.assertRegex(result.stderr, error)
                self.assertNotIn("Traceback", result.stderr)

    def test_evidence_pipes_do_not_block_the_command(self):
        self.save()
        for name in ("editor-after.json", "readings.toml"):
            with self.subTest(name=name):
                path = self.folder / name
                path.unlink()
                os.mkfifo(path)
                result = self.command()
                self.assertEqual(result.returncode, 1)
                self.assertIn("regular file", result.stderr)
