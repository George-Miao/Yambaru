"""Visual changes on one disposable guest's VKMS head, not flips or client frames.

Use static content with cursor blinking disabled. A CRC cannot say *what*
changed. VKMS can also compute one CRC for several vblanks when behind (Linux
vkms_composer_worker). Rates here describe that virtual output, not hardware.
"""

from collections import Counter
from collections.abc import Callable
from concurrent.futures import Future
from itertools import pairwise
from math import ceil, fsum, isfinite
import os
from pathlib import Path
from select import select
from statistics import median
from threading import Thread
from time import monotonic


def _records(data, deadline, limit):
    # DRM crtc_crc_read returns one whole, NUL-terminated record per read.
    for _ in range(limit):
        remaining = deadline - monotonic()
        if remaining <= 0 or not select([data], [], [], remaining)[0]:
            return
        record = data.read(128)
        if record is None:  # nonblocking read raced readiness
            continue
        fields = record.rstrip(b"\0").split()
        if len(fields) != 2 or not fields[0].startswith(b"0x"):
            raise ValueError("expected a numbered VKMS scanout record")
        try:
            sequence = int(fields[0], 16)
        except ValueError:
            raise ValueError("invalid VKMS frame number") from None
        yield sequence, fields[1]


class _Trace:
    def __init__(self, previous=None):
        self.previous = previous
        self.frames = 0
        self.repeats = 0
        self.dropped = 0
        self.changes = []

    def add(self, record):
        self.frames += 1
        sequence, pixels = record
        if self.previous is not None:
            last, before = self.previous
            step = (sequence - last) & 0xffffffff
            if step == 0 or step >= 1 << 31:  # duplicate or reset, not a wrap
                self.dropped = None
            elif self.dropped is not None:
                self.dropped += step - 1
            self.repeats = self.repeats + 1 if step == 1 and pixels == before else 0
            if pixels != before:
                self.changes.append(sequence)
        self.previous = record

    def report(self, status, refresh_mhz):
        # Do not charge holes in capture to the compositor. Nor do the repeats
        # before the first change or after the last belong to motion cadence.
        intervals = []
        unchanged = duration = None
        if status == "ok":
            unchanged = 0
            for a, b in pairwise(self.changes):
                step = (b - a) & 0xffffffff
                intervals.append(step * 1_000_000 / refresh_mhz)
                unchanged += step - 1
            duration = fsum(intervals)
        return dict(status=status, observed_frames=self.frames, changed_frames=len(self.changes),
                    dropped_records=self.dropped, intervals_ms=intervals,
                    duration_ms=duration, unchanged_refreshes=unchanged, **cadence(intervals))


def cadence(intervals):
    if not intervals:
        return dict(p50_ms=None, p99_ms=None, changed_fps=None)
    # Median and nearest-rank p99; never interpolate a tail beyond the data.
    ordered = sorted(intervals)
    n = len(ordered)
    middle = (ordered[(n - 1) // 2] + ordered[n // 2]) / 2
    return dict(p50_ms=middle, p99_ms=ordered[(99 * n - 1) // 100],
                changed_fps=1000 * n / fsum(intervals))


def summarize(samples):
    """Pool successful runs of one action at one mode. Never bridge runs."""
    if not samples:
        raise ValueError("no action samples")
    action = samples[0]["action"]
    refresh = samples[0]["refresh_mhz"]
    if any(s["action"] != action or s["refresh_mhz"] != refresh for s in samples):
        raise ValueError("group by action and refresh before pooling")
    good = [s for s in samples if s["status"] == "ok"]
    intervals = [ms for s in good for ms in s["intervals_ms"]]
    result = dict(action=action, refresh_mhz=refresh, runs=len(samples), ok=len(good),
                  statuses=dict(Counter(s["status"] for s in samples)),
                  interval_count=len(intervals), **cadence(intervals))
    for key in ("changed_frames", "unchanged_refreshes", "duration_ms", "first_change_ms", "cpu_ms"):
        values = [s[key] for s in good if s.get(key) is not None]
        result["median_" + key] = median(values) if values else None
    return result

def _dispatch(trigger):
    # Keep draining while the driver talks to clients or waits for state. A
    # driver must bound its own operations: Python cannot cancel a running call.
    result = Future()

    def run():
        try:
            trigger()
        except BaseException as error:
            result.set_exception(error)
        else:
            result.set_result(None)

    Thread(target=run, daemon=True).start()
    return result


class Scanout:
    def __init__(self, crc: Path, refresh_mhz: int, pid: int):
        if refresh_mhz <= 0 or pid <= 0:
            raise ValueError("expected positive refresh and compositor PID")
        self.crc = crc
        self.refresh_mhz = refresh_mhz
        self.pid = pid
        self.tick_ms = 1000 / os.sysconf("SC_CLK_TCK")
        self.pending = None

    def __enter__(self):
        (self.crc / "control").write_text("auto\n")
        # Keep the process file open across samples; never follow a reused PID.
        self.stat = Path(f"/proc/{self.pid}/stat").open("rb", buffering=0)
        return self

    def __exit__(self, *exc):
        self.stat.close()

    def _ticks(self):
        # /proc/PID/stat fields 14 and 15, all threads but not children. The
        # parenthesized comm before field 3 can itself contain ')' and spaces.
        self.stat.seek(0)
        fields = self.stat.read().rpartition(b") ")[2].split()
        if len(fields) < 13 or fields[0] == b"Z":
            raise RuntimeError("compositor exited during scanout sampling")
        return int(fields[11]) + int(fields[12])

    def _observe(self, data, records, motion, start, quiet):
        first = last = None
        after_trigger = 0
        for record in records:
            last = monotonic()
            motion.add(record)
            if first is None and motion.changes:
                first = (last - start) * 1000
            if self.pending is not None:
                if not self.pending.done():
                    continue
                if select([data], [], [], 0)[0]:
                    # Keep these observations, but they could all have been
                    # queued before the trigger confirmed its result.
                    continue
                self.pending.result()
                self.pending = None
                continue
            after_trigger += 1
            if (motion.changes and min(motion.repeats, after_trigger) >= quiet
                    and not select([data], [], [], 0)[0]):
                return "ok", first

        if self.pending is not None:
            if not self.pending.done():
                return "trigger_timeout", first
            self.pending.result()
            self.pending = None
        if motion.changes:
            return "settle_timeout", first
        # A stalled stream is not evidence of an unchanged image.
        if after_trigger < quiet or monotonic() - last > quiet * 1000 / self.refresh_mhz:
            return "capture_timeout", None
        return "no_change", None

    def sample(self, action: str, trigger: Callable[[], object], *, timeout: float = 8.0) -> dict:
        """Wait for quiet, dispatch once, observe a change and a quiet tail.

        first_change_ms is dispatch to first changed record read, including
        driver, CRC work and scheduling; not an input timestamp or flip time.
        duration_ms spans first to last change in nominal refresh periods.
        CPU and elapsed time run from dispatch through settle, excluding baseline.
        """
        if self.pending is not None:
            raise RuntimeError("previous trigger did not complete; discard this session")
        if not isfinite(timeout) or timeout <= 0:
            raise ValueError("expected a finite positive sample timeout")
        deadline = monotonic() + timeout
        limit = ceil(timeout * self.refresh_mhz / 1000) + 1
        # One fifth of a second of consecutive equal refreshes. A single
        # repeat inside an animation is not a settled endpoint.
        quiet = max(2, ceil(self.refresh_mhz / 5000))
        baseline = _Trace()
        status = "baseline_timeout"
        first = elapsed = cpu = None
        # Reopen for every action so idle time between samples cannot fill
        # DRM's bounded ring or leave stale baseline records in it.
        with (self.crc / "data").open("rb", buffering=0) as data:
            os.set_blocking(data.fileno(), False)
            records = _records(data, deadline, limit)
            for record in records:
                baseline.add(record)
                if baseline.repeats >= quiet and not select([data], [], [], 0)[0]:
                    break
            else:
                records = None

            motion = _Trace(baseline.previous)
            if records is not None and monotonic() < deadline:
                ticks = self._ticks()
                start = monotonic()
                self.pending = _dispatch(trigger)
                status, first = self._observe(data, records, motion, start, quiet)
                elapsed = (monotonic() - start) * 1000
                cpu = (self._ticks() - ticks) * self.tick_ms
                if motion.dropped != 0 and status != "trigger_timeout":
                    status = "capture_gap"
                    first = None

        return dict(action=action, refresh_mhz=self.refresh_mhz, baseline_frames=baseline.frames,
                    baseline_changes=len(baseline.changes), baseline_dropped_records=baseline.dropped,
                    quiet_refreshes=quiet, first_change_ms=first, elapsed_ms=elapsed,
                    cpu_ms=cpu, cpu_tick_ms=self.tick_ms, **motion.report(status, self.refresh_mhz))
