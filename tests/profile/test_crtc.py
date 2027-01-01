"""Offline timing cases; no DRM device or compositor required."""

import unittest

from crtc import _State, _timing


class Timing(unittest.TestCase):
    def test_poll_gap_is_not_a_long_motion_interval(self):
        changes = [
            _State(12_000_000, 1, 10, 10_000_000),
            _State(35_000_000, 2, 12, 30_000_000),
            _State(41_000_000, 1, 13, 40_000_000),
            _State(72_000_000, 2, 16, 70_000_000),
        ]
        gap = {"start_ns": changes[0].observed_ns, "end_ns": changes[1].observed_ns,
               "changes_before": 1, "missed": changes[1].missed_since(changes[0], 10_000_000)}
        result = _timing(11_000_000, changes, [gap])
        # The first associated vblank predates dispatch; the observation does not.
        self.assertEqual(result["first_change_ms"], 1.0)
        self.assertEqual(result["intervals_ms"], [23.0, 6.0, 31.0])
        self.assertEqual(result["missed_observations"], 1)
        self.assertEqual(result["unreliable_intervals"], [0, 1])

    def test_two_changes_in_one_epoch_keep_one_clock_for_the_whole_trace(self):
        changes = [
            _State(12_000_000, 1, 10, 10_000_000),
            _State(18_000_000, 2, 10, 10_000_000),
            _State(21_000_000, 1, 11, 20_000_000),
        ]
        result = _timing(0, changes, [])
        self.assertEqual(result["interval_clock"], "monotonic")
        self.assertEqual(result["intervals_ms"], [6.0, 3.0])
        self.assertEqual(result["unreliable_intervals"], [])

    def test_unavailable_vblank_and_gap_before_only_change(self):
        prev = _State(0, 1, None, None)
        change = _State(31_000_000, 2, None, None)
        gap = {"start_ns": 0, "end_ns": change.observed_ns, "changes_before": 0,
               "missed": change.missed_since(prev, 10_000_000)}
        result = _timing(0, [change], [gap])
        self.assertFalse(result["first_change_reliable"])
        self.assertEqual(result["missed_observations"], 2)
        self.assertEqual(result["intervals_ms"], [])
        self.assertEqual(result["unreliable_intervals"], [])
