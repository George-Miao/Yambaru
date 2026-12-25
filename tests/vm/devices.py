import re
from pathlib import Path
from subprocess import check_output, run

from evdev import AbsInfo, UInput, ecodes as e


KEYBOARD = {e.EV_KEY: range(e.KEY_ESC, e.KEY_KPDOT + 1)}
MOUSE = {
    e.EV_KEY: [e.BTN_LEFT, e.BTN_RIGHT, e.BTN_MIDDLE],
    e.EV_REL: [e.REL_X, e.REL_Y, e.REL_WHEEL],
}

# ELAN0524 libinput recording, touchpad-record.yml:
# https://gitlab.freedesktop.org/libinput/libinput/-/issues/1402
# Keep the evdev capabilities, not device IDs, host metadata or events.
X = AbsInfo(0, 0, 3864, 0, 0, 31)
Y = AbsInfo(0, 0, 2499, 0, 0, 31)
TOUCHPAD = {
    e.EV_KEY: [
        e.BTN_LEFT,
        e.BTN_TOUCH,
        e.BTN_TOOL_FINGER,
        e.BTN_TOOL_DOUBLETAP,
        e.BTN_TOOL_TRIPLETAP,
        e.BTN_TOOL_QUADTAP,
        e.BTN_TOOL_QUINTTAP,
    ],
    e.EV_ABS: [
        (e.ABS_X, X),
        (e.ABS_Y, Y),
        (e.ABS_MT_SLOT, AbsInfo(0, 0, 4, 0, 0, 0)),
        (e.ABS_MT_POSITION_X, X),
        (e.ABS_MT_POSITION_Y, Y),
        (e.ABS_MT_TOOL_TYPE, AbsInfo(0, 0, 2, 0, 0, 0)),
        (e.ABS_MT_TRACKING_ID, AbsInfo(0, 0, 65535, 0, 0, 0)),
    ],
    e.EV_MSC: [e.MSC_TIMESTAMP],
}


def check_udev(node, *expected):
    info = check_output(
        ["udevadm", "info", "--query=property", node], text=True
    )
    missing = set(expected).difference(info.splitlines())
    if missing:
        raise AssertionError(f"{node} missing {missing}:\n{info}")
    print(node, *expected)


def check_libinput(listing, expected):
    # Match each capability to its own node, not to QEMU's other devices.
    devices = {}
    for block in listing.strip().split("\n\n"):
        fields = dict(line.split(":", 1) for line in block.splitlines()
                      if ":" in line)
        if "Kernel" in fields:
            devices[fields["Kernel"].strip()] = fields["Capabilities"].split()
    for node, required in expected.items():
        if not required.issubset(devices.get(node, ())):
            raise AssertionError(f"{node} needs {required}:\n{listing}")
        print(node, *devices[node])


def vkms_node():
    # The pinned kernel registers VKMS on the faux bus. Never open an
    # unrelated primary node (including QEMU's display) to identify it.
    drm = Path("/sys/bus/faux/devices/vkms/drm")
    card, = drm.glob("card[0-9]*")
    if not any(status.read_text().strip() == "connected"
               for status in card.glob("card*-*/status")):
        raise AssertionError(f"no connected VKMS output on {card}")
    return Path("/dev/dri") / card.name


def check_kms(report):
    for field in (
        r'driver="vkms"',
        r"atomic=supported shim=none",
        r"crtc\.\d+\.OUT_FENCE_PTR=supported shim=none",
        r"plane\.\d+\.IN_FENCE_FD=supported shim=none",
        r"connector\.\d+\.HDR_OUTPUT_METADATA="
        r"(?:supported shim=none|unsupported fallback=SDR)",
    ):
        if not re.search(rf"^kms\.{field}$", report, re.MULTILINE):
            raise AssertionError(f"missing VKMS result for {field}:\n{report}")


def check_probe(report, node):
    # A second pad must not satisfy this pad's capability checks.
    header = "touchpad.native_drag+resolution.node="
    _, found, tail = report.partition(f"{header}{node}\n")
    if not found:
        raise AssertionError(f"probe missed {node}:\n{report}")
    lines = tail.partition(header)[0].splitlines()
    for expected in (
        "touchpad.resolution=abs:[31, 31] mt:[31, 31] units/mm",
        "touchpad.unaccelerated_units_per_mm=x:31 y:31",
        "touchpad.native_drag=supported",
    ):
        if not any(line == expected or line.startswith(expected + " ")
                   for line in lines):
            raise AssertionError(f"{node} missing {expected}:\n{report}")


def touchpad(internal=True):
    return UInput(
        TOUCHPAD,
        name="Yambaru Touchpad" if internal else "Yambaru External Touchpad",
        bustype=e.BUS_I2C if internal else e.BUS_USB,
        input_props=[e.INPUT_PROP_POINTER, e.INPUT_PROP_BUTTONPAD],
    )


def check_pad(pad, integration):
    node = pad.device.path
    check_udev(node, "ID_INPUT_TOUCHPAD=1", f"ID_INTEGRATION={integration}")
    slots = pad.device.absinfo(e.ABS_MT_SLOT)
    if slots.min != 0 or slots.max < 3:
        raise AssertionError(f"need at least four Type B slots: {slots}")
    for axis in (e.ABS_MT_POSITION_X, e.ABS_MT_POSITION_Y):
        info = pad.device.absinfo(axis)
        if info.resolution != 31:
            raise AssertionError(f"expected 31 units/mm: {axis} {info}")


def main():
    with (
        UInput(KEYBOARD, name="Yambaru Keyboard") as keyboard,
        UInput(MOUSE, name="Yambaru Mouse") as mouse,
        touchpad() as pad,
    ):
        keys = keyboard.device.path
        pointer = mouse.device.path
        node = pad.device.path
        run([
            "udevadm", "wait", "--initialized=yes", "--timeout=10",
            keys, pointer, node,
        ], check=True)
        check_udev(keys, "ID_INPUT_KEYBOARD=1")
        check_udev(pointer, "ID_INPUT_MOUSE=1")
        check_pad(pad, "internal")

        listing = check_output(["libinput", "list-devices"], text=True)
        check_libinput(listing, {
            keys: {"keyboard"},
            pointer: {"pointer"},
            node: {"pointer", "gesture"},
        })
        with vkms_node().open("rb") as card:
            report = check_output(
                ["yambaru", "--probe", "--kms-stdin"], stdin=card, text=True
            )
        check_kms(report)
        check_probe(report, node)
        print(report)


if __name__ == "__main__":
    main()
