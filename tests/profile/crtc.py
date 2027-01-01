"""Observe primary framebuffer state, not pixels, page-flip completion or panel latency."""

from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
import ctypes as c
import errno
import os
from pathlib import Path
from time import monotonic_ns, sleep
from typing import NamedTuple


# Only the prefixes read here. libdrm allocates and frees the full objects.
class _Connector(c.Structure):
    _fields_ = [(name, c.c_uint32) for name in (
        "connector_id", "encoder_id", "connector_type", "connector_type_id", "connection"
    )]


class _Encoder(c.Structure):
    _fields_ = [(name, c.c_uint32) for name in ("encoder_id", "encoder_type", "crtc_id")]


class _Crtc(c.Structure):
    _fields_ = [(name, c.c_uint32) for name in (
        "crtc_id", "buffer_id", "x", "y", "width", "height", "mode_valid"
    )] + [("mode", c.c_ubyte * 68)]  # drmModeModeInfo, compared verbatim.


def _libdrm():
    path = os.environ.get("YAMBARU_PROFILE_DRM")
    if path is not None and not os.path.isabs(path):
        raise ValueError("YAMBARU_PROFILE_DRM must be absolute")
    lib = c.CDLL(path or "libdrm.so.2", use_errno=True)
    for name, kind in (("Connector", _Connector), ("Encoder", _Encoder), ("Crtc", _Crtc)):
        # GetConnector (without Current) can force a probe.
        get = getattr(lib, "drmModeGet" + ("ConnectorCurrent" if name == "Connector" else name))
        get.argtypes = [c.c_int, c.c_uint32]
        get.restype = c.POINTER(kind)
        free = getattr(lib, "drmModeFree" + name)
        free.argtypes = [c.POINTER(kind)]
        free.restype = None
    lib.drmIsMaster.argtypes = [c.c_int]
    lib.drmIsMaster.restype = c.c_int
    lib.drmCrtcGetSequence.argtypes = [c.c_int, c.c_uint32, c.POINTER(c.c_uint64), c.POINTER(c.c_uint64)]
    lib.drmCrtcGetSequence.restype = c.c_int
    return lib


class _State(NamedTuple):
    observed_ns: int
    fb_id: int
    sequence: int | None
    vblank_ns: int | None
    read_ns: int = 0

    def missed_since(self, prev, period):
        if self.sequence is None:
            # A lower bound on unobserved full periods, not a count of lost flips.
            return max(0, (self.observed_ns - prev.observed_ns) // period - 1)
        return self.sequence - prev.sequence - 1 if self.sequence > prev.sequence else 0


def _timing(start, changes, gaps):
    # The two ioctls are not atomic. Use one monotonic clock for all
    # intervals. Vblank sequences only reveal gaps, never presentation.
    pairs = list(zip(changes, changes[1:]))
    unreliable = set()
    for gap in gaps:
        # A blind spot ending on a change also makes its outgoing interval suspect.
        index = gap["changes_before"] - 1
        if index >= 0 and index < len(pairs):
            unreliable.add(index)
        if index + 1 < len(pairs) and changes[index + 1].observed_ns == gap["end_ns"]:
            unreliable.add(index + 1)
    return {
        "changed_frames": len(changes),
        "first_change_ms": (changes[0].observed_ns - start) / 1e6,
        "duration_ms": (changes[-1].observed_ns - changes[0].observed_ns) / 1e6,
        "last_change_ms": (changes[-1].observed_ns - start) / 1e6,
        "interval_clock": "monotonic",
        "intervals_ms": [(b.observed_ns - a.observed_ns) / 1e6 for a, b in pairs],
        "unreliable_intervals": sorted(unreliable),
        "first_change_reliable": not gaps or gaps[0]["changes_before"] > 0,
        "missed_observations": sum(gap["missed"] for gap in gaps),
        "sample_gaps": gaps,
        "trigger_ns": start,
        "changes": [change._asdict() for change in changes],
    }


class Crtc:
    def __init__(self, card: Path, connector_id: int, refresh_mhz: int, pid: int):
        if refresh_mhz <= 0:
            raise ValueError("missing refresh rate")
        self.card = card
        self.connector = connector_id
        self.refresh = refresh_mhz
        self.stat = Path(f"/proc/{pid}/stat")
        self.drm = _libdrm()

    def __enter__(self):
        self.fd = os.open(self.card, os.O_RDONLY | os.O_CLOEXEC)
        try:
            # Even O_RDONLY may acquire master if the session dropped it
            # between the final IPC receipt and open. Never retain it.
            if self.drm.drmIsMaster(self.fd):
                raise RuntimeError("observer unexpectedly acquired DRM master")
            self.encoder, self.crtc = self._route()
            self.mode, _, _, _ = self._primary()
            self.process, _ = self._cpu()
            return self
        except BaseException:
            os.close(self.fd)
            raise

    def __exit__(self, *exc):
        os.close(self.fd)

    def _route(self):
        connector = self.drm.drmModeGetConnectorCurrent(self.fd, self.connector)
        if not connector:
            raise RuntimeError("cannot read DRM connector")
        try:
            encoder_id = connector.contents.encoder_id
            if connector.contents.connection != 1 or not encoder_id:
                raise RuntimeError("connector disconnected or inactive")
        finally:
            self.drm.drmModeFreeConnector(connector)
        encoder = self.drm.drmModeGetEncoder(self.fd, encoder_id)
        if not encoder:
            raise RuntimeError("cannot read DRM encoder")
        try:
            if not encoder.contents.crtc_id:
                raise RuntimeError("encoder has no active CRTC")
            return encoder_id, encoder.contents.crtc_id
        finally:
            self.drm.drmModeFreeEncoder(encoder)

    def _primary(self):
        start = monotonic_ns()
        crtc = self.drm.drmModeGetCrtc(self.fd, self.crtc)
        observed = monotonic_ns()
        if not crtc:
            raise RuntimeError("cannot read DRM CRTC")
        try:
            if not crtc.contents.mode_valid or not crtc.contents.buffer_id:
                raise RuntimeError("no active mode or primary framebuffer")
            return bytes(crtc.contents.mode), crtc.contents.buffer_id, observed, observed - start
        finally:
            self.drm.drmModeFreeCrtc(crtc)

    def _cpu(self):
        # comm can itself contain spaces and parentheses. Fields 14, 15 and 22.
        fields = self.stat.read_bytes().rsplit(b")", 1)[1].split()
        if fields[0] in (b"Z", b"X"):
            raise RuntimeError("compositor exited")
        return fields[19], int(fields[11]) + int(fields[12])

    def _check(self):
        if not os.path.samestat(os.fstat(self.fd), self.card.stat()) or self._route() != (self.encoder, self.crtc):
            raise RuntimeError("DRM device or connector routing changed")
        process, ticks = self._cpu()
        if process != self.process:
            raise RuntimeError("compositor PID reused")
        return ticks

    def _observe(self, sequence=True):
        mode, fb, observed, duration = self._primary()
        if mode != self.mode:
            raise RuntimeError("CRTC mode changed")
        if sequence:
            seq, stamp = c.c_uint64(), c.c_uint64()
            if self.drm.drmCrtcGetSequence(self.fd, self.crtc, c.byref(seq), c.byref(stamp)):
                error = c.get_errno()
                if error not in (errno.ENOTTY, errno.EINVAL, errno.EOPNOTSUPP):
                    raise OSError(error, os.strerror(error))
            elif seq.value and stamp.value:
                return _State(observed, fb, seq.value, stamp.value, duration)
        return _State(observed, fb, None, None, duration)

    def sample(self, action: str, trigger: Callable[[], None], timeout=10) -> dict:
        """Time from dispatch to last observed change; CPU includes the quiet tail.

        The trigger must bound its own waits: join it even on failure so no actions
        can outlive the measurement and race the caller's cleanup.
        """
        period = round(1e12 / self.refresh)
        quiet = max(200_000_000, 6 * period)
        stall = max(100_000_000, 5 * period)
        deadline = monotonic_ns() + int(timeout * 1e9)
        self._check()
        prev = self._observe()
        quiet_since = advanced = prev.observed_ns
        changes, gaps = [], []
        task = None
        max_gap = 0
        with ThreadPoolExecutor(max_workers=1) as pool:
            while True:
                sleep(min(0.001, period / 8e9))
                cur = self._observe(prev.sequence is not None)
                now = cur.observed_ns
                if now >= deadline:
                    phase = "quiet baseline" if task is None else "primary change and quiet tail"
                    raise TimeoutError(f"{action}: timed out waiting for {phase}")
                if prev.sequence is not None:
                    if cur.sequence is None or cur.sequence < prev.sequence:
                        raise RuntimeError("lost CRTC sequence")
                    if cur.sequence > prev.sequence:
                        if cur.vblank_ns <= prev.vblank_ns:
                            raise RuntimeError("non-advancing vblank timestamps")
                        advanced = now
                    elif now - advanced >= stall:
                        raise RuntimeError("CRTC sequence stalled")
                elapsed = now - prev.observed_ns
                if elapsed >= stall:
                    raise RuntimeError("CRTC observer stalled")
                missed = cur.missed_since(prev, period)
                changed = cur.fb_id != prev.fb_id
                # A blocked read gives no evidence of which frame was
                # active for the wait, even within one nominal refresh.
                gap = elapsed >= period or missed or cur.read_ns >= period // 8
                if changed or gap:
                    quiet_since = now
                if task is None:
                    if now - quiet_since >= quiet:
                        ticks = self._check()
                        start = monotonic_ns()
                        task = pool.submit(trigger)
                else:
                    max_gap = max(max_gap, elapsed)
                    if gap:
                        gaps.append({"start_ns": prev.observed_ns, "end_ns": now,
                                     "missed": missed, "read_ns": cur.read_ns, "changes_before": len(changes)})
                    if changed:
                        changes.append(cur)
                    if not task.done():
                        quiet_since = now
                    else:
                        task.result()
                        if changes and now - quiet_since >= quiet:
                            break
                prev = cur
        cpu = self._check() - ticks
        return {
            "action": action,
            "status": "ok",
            "refresh_mhz": self.refresh,
            "cpu_ms": cpu * 1000 / os.sysconf("SC_CLK_TCK"),
            "cpu_window_ms": (monotonic_ns() - start) / 1e6,
            "max_sample_gap_ms": max_gap / 1e6,
            **_timing(start, changes, gaps),
        }
