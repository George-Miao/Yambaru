"""Guest-only input generator and differential libinput checks."""

from contextlib import contextmanager
from fcntl import ioctl
from struct import pack
from subprocess import PIPE, Popen, run
from time import CLOCK_MONOTONIC, sleep

from evdev import ecodes as e

from devices import X, Y, check_pad, touchpad


TOOLS = (e.BTN_TOOL_FINGER, e.BTN_TOOL_DOUBLETAP, e.BTN_TOOL_TRIPLETAP,
         e.BTN_TOOL_QUADTAP, e.BTN_TOOL_QUINTTAP)
LEFT = str(e.BTN_LEFT)


class Pad:
    def __init__(self, device):
        self.device = device
        self.node = device.device.path
        # EVIOCSCLOCKID = _IOW('E', 0xa0, int) on x86_64. Read this
        # node's SYN_REPORTs on libinput's clock, never dispatch time.
        ioctl(device.device.fd, 0x400445A0, pack("i", CLOCK_MONOTONIC))
        self.contacts = 0
        self.tracking = 0
        self.x = 820

    def frame(self, count, dx=0, y=1100, *, spacing=340):
        # Only the trailing contacts lift. Recontact always gets new IDs.
        x = self.x + dx
        if not (0 <= count <= len(TOOLS) and Y.min <= y <= Y.max
                and X.min <= x <= X.max - spacing * (count - 1)):
            raise ValueError((count, x, y))
        write = self.device.write
        write(e.EV_KEY, e.BTN_TOUCH, int(count > 0))
        for slot in range(max(count, self.contacts)):
            write(e.EV_ABS, e.ABS_MT_SLOT, slot)
            if slot >= count:
                write(e.EV_ABS, e.ABS_MT_TRACKING_ID, -1)
                continue
            if slot >= self.contacts:
                self.tracking += 1
                write(e.EV_ABS, e.ABS_MT_TRACKING_ID, self.tracking)
            write(e.EV_ABS, e.ABS_MT_POSITION_X, x + slot * spacing)
            write(e.EV_ABS, e.ABS_MT_POSITION_Y, y)
        if count != self.contacts:
            if self.contacts:
                write(e.EV_KEY, TOOLS[self.contacts - 1], 0)
            if count:
                write(e.EV_KEY, TOOLS[count - 1], 1)
        if count:
            write(e.EV_ABS, e.ABS_X, x)
            write(e.EV_ABS, e.ABS_Y, y)
        self.device.syn()
        report = list(self.device.device.read())
        syn = report[-1]
        assert syn.type == e.EV_SYN and syn.code == e.SYN_REPORT, report
        stamp = syn.sec * 1_000_000 + syn.usec
        assert all(ev.sec == syn.sec and ev.usec == syn.usec for ev in report)
        print("SYN_REPORT", stamp, "slots", count, "x", x, "y", y)
        self.contacts = count
        self.x = x if count else 820
        # Pace the device, never a readiness or delivery assertion.
        sleep(0.005)
        return stamp

    def tiny(self):
        self.frame(1)
        self.frame(1, 6)
        self.frame(1, 70)
        tiny = [self.frame(1, 1, 1100 + n) for n in range(1, 7)]
        self.frame(0)
        return tiny

    def fast(self, pending=True):
        self.frame(3)
        # libinput 1.32 tp_process_state resets motion history on a
        # finger-count change AND the next sample. Cover both a pending
        # delta and a decision before tp_get_delta can return nonzero.
        if pending:
            self.frame(3, 6)
        return [self.frame(3, 70) for _ in range(5)]

    def continue_with(self, count):
        self.frame(count)
        # Continue through libinput's 100 ms finger-count debounce.
        return [self.frame(count, 8) for _ in range(30)]

    def recontact(self):
        release = self.frame(0)
        again = self.continue_with(3)
        assert again[0] - release < 100_000, "outside recontact grace"
        return again


@contextmanager
def open_pad(internal=True):
    # A newly created event node can reuse the minor of the last pad
    # while udev still has that device's ID_INTEGRATION in its database.
    run(["udevadm", "settle", "--timeout=10"], check=True)
    with touchpad(internal) as device:
        run(["udevadm", "wait", "--initialized=yes", "--timeout=10",
             device.device.path], check=True)
        check_pad(device, "internal" if internal else "external")
        yield Pad(device)


@contextmanager
def observe(build, pad, tap):
    with Popen([build, pad.node, tap], stdout=PIPE, text=True) as proc:
        try:
            assert proc.stdout.readline() == "ready\n", (build, pad.node)
            yield proc
        finally:
            if proc.poll() is None:
                proc.kill()


def events(proc):
    output, _ = proc.communicate(timeout=6)
    print(proc.args, output, flush=True)
    assert proc.returncode == 0, proc.args
    return [line.split() for line in output.splitlines()]


def check_fast(stock, patched, frames, pending):
    # The precise stock decision frame, not just any motion before lift.
    stamp = str(frames[0])
    assert stock[0] == ["begin", stamp, "3"] and stock[-1][0] == "end", stock
    assert len(stock) > 2 and all(row[2] == "3" for row in stock)
    assert all(row[0] == "swipe" for row in stock[1:-1]), stock
    assert patched[0] == ["down", stamp, LEFT], patched
    assert patched[-1] == ["up", stock[-1][1], LEFT], patched
    motions = frames if pending else frames[1:]
    assert patched[1:-1] == [
        ["motion", str(t), "70", "0"] for t in motions
    ], patched


def reject_lost_motion(stock, patched, frames):
    # Mutate the real guest capture. Dropping the pending decision-frame
    # delta must not pass as the fresh-contact history boundary.
    try:
        check_fast(stock, patched[:1] + patched[2:], frames, pending=True)
    except AssertionError:
        return
    raise AssertionError("accepted missing pending motion")


def compare(internal, tap, pending):
    with (
        open_pad(internal) as pad,
        observe("stock", pad, tap) as stock,
        observe("patched", pad, tap) as patched,
    ):
        frames = pad.fast(pending)
        pad.frame(0)
        before = events(stock)
        after = events(patched)
        if internal and tap == "on":
            check_fast(before, after, frames, pending)
            if pending:
                reject_lost_motion(before, after, frames)
        else:
            assert before and before == after, (before, after)


def check_lifts():
    with open_pad() as pad, observe("patched", pad, "on") as observer:
        for count, dx in ((6, 0), (3, X.max)):
            try:
                pad.frame(count, dx)
            except ValueError:
                continue
            raise AssertionError("emitted a frame beyond the device descriptor")
        tiny = pad.tiny()
        pad.fast()
        fine = [pad.frame(3, 1) for _ in range(6)]
        pad.frame(0)
        received = events(observer)
        assert ["motion", str(tiny[-1]), "1", "1"] in received, received
        assert all(["motion", str(t), "1", "0"] in received for t in fine)

    with open_pad() as pad, observe("patched", pad, "on") as observer:
        fast = pad.fast()
        again = pad.recontact()
        two = pad.continue_with(2)
        pad.frame(0)
        received = events(observer)
        assert received[0] == ["down", str(fast[0]), LEFT]
        assert received[-1][::2] == ["up", LEFT]
        assert all(row[0] == "motion" for row in received[1:-1])
        for phase in (again, two):
            assert any(int(row[1]) in phase for row in received[1:-1])

    with open_pad() as pad, observe("patched", pad, "on") as observer:
        pad.fast()
        pad.frame(1)
        # Require release with one finger still down.
        received = events(observer)
        assert received[-1][::2] == ["up", LEFT]
        pad.frame(0)


if __name__ == "__main__":
    for pending in (True, False):
        compare(True, "on", pending)
        compare(True, "off", pending)
        compare(False, "on", pending)
    check_lifts()
