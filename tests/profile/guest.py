"""Disposable VM. Only the controller opens VKMS debugfs; clients run as pilot."""

import json
import os
from pathlib import Path
from socket import AF_UNIX, socket
from subprocess import check_output
import sys

from devices import vkms_node
from workload import desktop_session, measure, steps


RUNTIME = Path("/run/user/1000")
CONTROL = RUNTIME / "motion.sock"


def send(stream, message):
    stream.write(json.dumps(message).encode() + b"\n")
    stream.flush()


def receive(stream):
    data = stream.readline()
    if not data:
        raise RuntimeError("profile peer closed before completing the workload")
    return json.loads(data)


def login():
    if os.getuid() != 1000 or os.ttyname(0) != "/dev/tty1" or os.access("/dev/uinput", os.W_OK):
        raise PermissionError("expected the unprivileged guest login")
    with socket(AF_UNIX) as listener:
        listener.settimeout(90)
        listener.bind(str(CONTROL))
        listener.listen(1)
        connection, _ = listener.accept()
        with connection, connection.makefile("rwb") as stream:
            connection.settimeout(25)
            params = receive(stream)
            with desktop_session(params, Path.home() / "workload", RUNTIME) as (ready, perform):
                send(stream, ready)
                for step in steps(params["rounds"]):
                    if receive(stream) != step[0]:
                        raise ValueError("action sequence changed")
                    send(stream, perform(*step))
                if receive(stream) != "done":
                    raise RuntimeError("missing final observation")


def controller(name, terminal, rounds):
    accelerator = check_output(["systemd-detect-virt", "--vm"], text=True).strip()
    if os.getuid() or accelerator not in ("kvm", "qemu"):
        raise PermissionError("expected a disposable QEMU guest")
    card = vkms_node()
    vkms, = (Path("/sys/class/drm") / card.name).glob("card*-Virtual-*/status")
    render, = card.parent.glob("renderD*")
    gl, = (Path("/sys/class/drm") / render.name / "device/drm").glob("card*/card*-*/status")
    active, inactive = (vkms, gl) if name == "vulkan" else (gl, vkms)
    inactive.write_text("off\n")
    if inactive.read_text().strip() != "disconnected" or active.read_text().strip() != "connected":
        raise RuntimeError("expected exactly one connected guest output")
    params = dict(name=name, terminal=terminal, rounds=int(rounds), guest=True, accelerator=accelerator,
                  width=1280, height=720, scale=1., connector=active.parent.name.split("-", 1)[1],
                  render_node=str(render), card=str(card.parent / active.parent.parent.name),
                  connector_id=int((active.parent / "connector_id").read_text()),
                  refresh_mhz=60000 if name == "vulkan" else 74998,
                  observer="vkms-crc" if name == "vulkan" else "virtio-primary")
    with socket(AF_UNIX) as connection:
        connection.settimeout(90)
        connection.connect(str(CONTROL))
        with connection.makefile("rwb") as stream:
            send(stream, params)
            ready = receive(stream)
            if Path(f"/proc/{ready['pid']}").stat().st_uid != 1000:
                raise PermissionError("invalid guest compositor owner")
            connection.settimeout(15)

            def perform(action, target, space):
                send(stream, action)
                return receive(stream)

            report = measure(params, ready, perform)
            send(stream, "done")
            Path(f"/run/{name}.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    if not Path("/etc/motion-guest").is_file():
        raise PermissionError("only available in the profile VM")
    if sys.argv[1:] == ["--login"]:
        login()
    else:
        controller(*sys.argv[1:])
