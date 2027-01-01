"""Replay numbered records and process accounting without a device or process."""

from concurrent.futures import Future
import json
from unittest import TestCase
from unittest.mock import MagicMock, patch

from scanout import Scanout, summarize


def replay(motion, *, startup="aaaaa", start=0, jump=0, buffered=(), finish=0,
           refresh=20_000, timeout=8.0):
    # 20 Hz by default: four equal intervals for quiet. Reads arrive one
    # refresh apart unless the caller has marked already queued records.
    pixels = startup + motion
    position = 0
    now = 0.0
    pending = Future()
    dispatched = None

    def dispatch(trigger):
        nonlocal dispatched
        trigger()
        dispatched = position
        if finish == 0:
            pending.set_result(None)
        return pending

    def ready(readers, writers, errors, remaining):
        nonlocal now
        if remaining == 0:
            return (readers if position in buffered else [], [], [])
        period = 1000 / refresh
        if position == len(pixels) or remaining < period:
            now += remaining
            return [], [], []
        now += period
        return readers, [], []

    def read(size):
        nonlocal position
        number = start + position + (jump if position >= len(startup) + 1 else 0)
        value = ord(pixels[position])
        position += 1
        if dispatched is not None and position == dispatched + finish:
            pending.set_result(None)
        return f"0x{number & 0xffffffff:08x} 0x{value:08x}\n\0".encode()

    crc = MagicMock()
    data = crc.__truediv__.return_value.open.return_value.__enter__.return_value
    data.read.side_effect = read
    # The comm can contain a closing paren. Ignore CPU used by children.
    stat = b"321 (task ) name) S 1 2 3 4 5 6 7 8 9 10 "
    with (patch("scanout.Path.open") as proc, patch("scanout.os.set_blocking"),
          patch("scanout.os.sysconf", return_value=100), patch("scanout.select", ready),
          patch("scanout.monotonic", lambda: now), patch("scanout._dispatch", dispatch)):
        proc.return_value.read.side_effect = [stat + b"30 4 12 22", stat + b"31 6 50 60"]
        with Scanout(crc, refresh, 321) as sampler:
            result = sampler.sample("switch", lambda: None, timeout=timeout)
    if dispatched is not None and dispatched != len(startup):
        raise AssertionError(f"triggered at frame {dispatched} rather than {len(startup)}")
    return result


class ScanoutTest(TestCase):
    def test_startup_backlog_slow_trigger_wrap_and_idle_repeats(self):
        # Don't trigger at the first quiet run: the startup change is queued.
        # Changed sequences are fffffffe, ffffffff, 2, 4. Three in-motion
        # repeats, not the two before movement or the four after it.
        result = replay("bbcdddeefffff", startup="aaaaabbbbb", buffered=(5,),
                        start=0xfffffff2, finish=8)
        self.assertEqual(result["status"], "ok")
        self.assertEqual(result["baseline_changes"], 1)
        self.assertEqual(result["observed_frames"], 13)
        self.assertEqual(result["changed_frames"], 4)
        self.assertEqual(result["dropped_records"], 0)
        self.assertAlmostEqual(result["first_change_ms"], 150)
        self.assertAlmostEqual(result["elapsed_ms"], 650)
        self.assertEqual(result["cpu_ms"], 30)
        self.assertEqual(result["intervals_ms"], [50, 150, 100])
        self.assertEqual(result["p50_ms"], 100)
        self.assertEqual(result["p99_ms"], 150)
        self.assertEqual(result["unchanged_refreshes"], 3)
        self.assertEqual(result["duration_ms"], 300)
        self.assertEqual(result["changed_fps"], 10)
        self.assertNotIn("0x00000061", json.dumps(result))

    def test_witness_does_not_turn_queued_repeats_into_a_settled_image(self):
        # Confirmation arrives with four old repeats still waiting. A slow
        # final redraw follows the first drained boundary.
        result = replay("bbbbbccccc", buffered=(6, 7, 8, 9), finish=1)
        self.assertEqual(result["status"], "ok")
        self.assertEqual(result["intervals_ms"], [250])
        self.assertEqual(result["changed_frames"], 2)

    def test_one_visible_update_is_not_an_interval(self):
        result = replay("abbbbb")
        self.assertEqual(result["status"], "ok")
        self.assertEqual(result["changed_frames"], 1)
        self.assertEqual(result["duration_ms"], 0)
        self.assertEqual(result["intervals_ms"], [])
        for field in ("changed_fps", "p50_ms", "p99_ms"):
            self.assertIsNone(result[field])

    def test_fractional_refresh_is_not_rounded_to_hertz(self):
        result = replay("bb" + "c" * 13, startup="a" * 13, refresh=59_940)
        self.assertAlmostEqual(result["duration_ms"], 2_000_000 / 59_940)
        self.assertAlmostEqual(result["changed_fps"], 29.97)

    def test_lost_duplicate_or_rewound_sequence_invalidates_cadence(self):
        for jump, dropped in ((2, 2), (-1, None), (-2, None)):
            with self.subTest(jump=jump):
                result = replay("bccccc", jump=jump)
                self.assertEqual(result["status"], "capture_gap")
                self.assertEqual(result["dropped_records"], dropped)
                self.assertEqual(result["intervals_ms"], [])
                self.assertIsNone(result["unchanged_refreshes"])
                self.assertIsNone(result["changed_fps"])

    def test_deadlines_do_not_turn_partial_runs_into_measurements(self):
        unstable = replay("", startup="abababab")
        self.assertEqual(unstable["status"], "baseline_timeout")
        self.assertIsNone(unstable["cpu_ms"])
        self.assertEqual(replay("")["status"], "capture_timeout")
        self.assertEqual(replay("aaaaaa")["status"], "capture_timeout")
        self.assertEqual(replay("a" * 20, timeout=0.8)["status"], "no_change")
        self.assertEqual(replay("b" * 20, finish=30, timeout=0.8)["status"], "trigger_timeout")
        changing = replay("bcbcbcbcbcbcbcbcbcbc", timeout=0.8)
        self.assertEqual(changing["status"], "settle_timeout")
        self.assertIsNone(changing["p99_ms"])

    def test_pool_raw_intervals_without_bridging_actions_or_counting_failures(self):
        long = replay("bcdddeeeee")  # [50, 50, 150]
        short = replay("bbccccc")  # [100]
        failed = replay("bcde")
        report = summarize([long, short, failed])
        self.assertEqual(report["statuses"], {"ok": 2, "settle_timeout": 1})
        self.assertEqual(report["interval_count"], 4)
        self.assertEqual(report["p50_ms"], 75)
        self.assertEqual(report["p99_ms"], 150)
        self.assertAlmostEqual(report["changed_fps"], 4000 / 350)
        self.assertIsNone(summarize([failed])["p99_ms"])
        with self.assertRaises(ValueError):
            summarize([short, dict(long, action="fullscreen")])
        with self.assertRaises(ValueError):
            summarize([short, dict(long, refresh_mhz=60_000)])
