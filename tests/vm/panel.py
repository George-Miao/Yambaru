"""Guest uinput devices and USB touch panels."""

from contextlib import contextmanager
from subprocess import run

from evdev import AbsInfo, UInput, ecodes as e

from devices import check_udev


SCREEN = "Yambaru USB Touchscreen"
TABLET = "Yambaru Drawing Tablet"
COUNTS_PER_PIXEL = 32


SINGLE_TOUCH = {
    e.EV_KEY: [e.BTN_TOUCH],
    e.EV_ABS: [
        (e.ABS_X, AbsInfo(0, 0, 32767, 0, 0, 128)),
        (e.ABS_Y, AbsInfo(0, 0, 18431, 0, 0, 128)),
    ],
}


PROTOCOL_A = {
    **SINGLE_TOUCH,
    e.EV_ABS: [
        *SINGLE_TOUCH[e.EV_ABS],
        (e.ABS_MT_POSITION_X, AbsInfo(0, 0, 32767, 0, 0, 128)),
        (e.ABS_MT_POSITION_Y, AbsInfo(0, 0, 18431, 0, 0, 128)),
    ],
}


@contextmanager
def device(caps, name, bus, *tags, input_props=()):
    run(["udevadm", "settle", "--timeout=10"], check=True)
    with UInput(caps, name=name, bustype=bus, input_props=input_props) as dev:
        node = dev.device.path
        run(["udevadm", "wait", "--initialized=yes", "--timeout=10", node], check=True)
        check_udev(node, *tags)
        yield dev


def open_tablet():
    # 256 x 144 mm indirect tablet, 128 counts/mm and 12-bit pressure.
    caps = {
        e.EV_KEY: [e.BTN_TOOL_PEN, e.BTN_TOUCH, e.BTN_STYLUS],
        e.EV_ABS: [
            *SINGLE_TOUCH[e.EV_ABS],
            (e.ABS_PRESSURE, AbsInfo(0, 0, 4095, 0, 0, 0)),
        ],
    }
    return device(caps, TABLET, e.BUS_USB, "ID_INPUT_TABLET=1",
                  input_props=[e.INPUT_PROP_POINTER])


def pen_report(pen, x=None, *, pressure=0, button=False):
    pen.write(e.EV_KEY, e.BTN_TOUCH, int(pressure > 0))
    pen.write(e.EV_KEY, e.BTN_TOOL_PEN, int(x is not None))
    pen.write(e.EV_KEY, e.BTN_STYLUS, int(button))
    pen.write(e.EV_ABS, e.ABS_PRESSURE, pressure)
    if x is not None:
        pen.write(e.EV_ABS, e.ABS_X, x)
        pen.write(e.EV_ABS, e.ABS_Y, 9216)
    pen.syn()


def open_screen(head):
    x, y = (AbsInfo(0, 0, head[axis] * COUNTS_PER_PIXEL - 1, 0, 0, 128)
            for axis in ("width", "height"))
    caps = {
        e.EV_KEY: [e.BTN_TOUCH],
        e.EV_ABS: [
            (e.ABS_X, x), (e.ABS_Y, y),
            (e.ABS_MT_SLOT, AbsInfo(0, 0, 1, 0, 0, 0)),
            (e.ABS_MT_TRACKING_ID, AbsInfo(0, 0, 65535, 0, 0, 0)),
            (e.ABS_MT_POSITION_X, x), (e.ABS_MT_POSITION_Y, y),
        ],
    }
    return device(caps, SCREEN, e.BUS_USB, "ID_INPUT_TOUCHSCREEN=1",
                  input_props=[e.INPUT_PROP_DIRECT])


def touch_report(screen, *points, tracking=None):
    # Type B slots. Mirror the first contact on the single-touch axes.
    write = screen.write
    write(e.EV_KEY, e.BTN_TOUCH, int(points[0] is not None))
    for slot, point in enumerate(points):
        write(e.EV_ABS, e.ABS_MT_SLOT, slot)
        if point is None:
            write(e.EV_ABS, e.ABS_MT_TRACKING_ID, -1)
            continue
        if tracking is not None:
            write(e.EV_ABS, e.ABS_MT_TRACKING_ID, tracking + slot)
        x, y = point
        write(e.EV_ABS, e.ABS_MT_POSITION_X, x * COUNTS_PER_PIXEL)
        write(e.EV_ABS, e.ABS_MT_POSITION_Y, y * COUNTS_PER_PIXEL)
        if slot == 0:
            write(e.EV_ABS, e.ABS_X, x * COUNTS_PER_PIXEL)
            write(e.EV_ABS, e.ABS_Y, y * COUNTS_PER_PIXEL)
    screen.syn()


def contact(screen, down, *, protocol_a=False):
    screen.write(e.EV_KEY, e.BTN_TOUCH, int(down))
    if down:
        # Center of the left column on an upright two-column display.
        screen.write(e.EV_ABS, e.ABS_X, 8192)
        screen.write(e.EV_ABS, e.ABS_Y, 9216)
        if protocol_a:
            screen.write(e.EV_ABS, e.ABS_MT_POSITION_X, 8192)
            screen.write(e.EV_ABS, e.ABS_MT_POSITION_Y, 9216)
            screen.write(e.EV_SYN, e.SYN_MT_REPORT, 0)
    screen.syn()
