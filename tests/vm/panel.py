"""Single-touch and slotless multi-touch USB panels."""

from evdev import AbsInfo, ecodes as e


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
