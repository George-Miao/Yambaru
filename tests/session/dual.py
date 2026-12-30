"""Two-head VKMS helpers for guarded, offline installed logins."""

from pathlib import Path

from lock import native, wait_for
from session import DEFAULT_TIMING, DISPLAY, RUNTIME, check_login, installed_ready


START = Path("/run/start-yambaru")
PORT = Path("/sys/kernel/config/vkms/dual/connectors/v1/status")
SIZE = DEFAULT_TIMING[:2]


def connectors():
    cards = list(Path("/sys/bus/faux/devices/dual/drm").glob("card[0-9]*"))
    if len(cards) != 1 or not PORT.is_file():
        return None
    ports = sorted(cards[0].glob("card*-Virtual-*/status"))
    if len(ports) == 2 and all(p.read_text().strip() == "connected" for p in ports):
        return tuple(p.parent.name.split("-", 1)[1] for p in ports)


def start(first):
    START.write_text(first + "\n")
    wait_for(lambda: installed_ready() and (RUNTIME / "yambaru.sock").is_socket() and
             (RUNTIME / DISPLAY).is_socket())
    check_login()


def confirmed(expected):
    state = native()
    if not state["active"] or "lock" in state or state["seat"]["keys_down"]:
        return None
    outputs = {h["connector"]: h for h in state["outputs"]}
    if outputs.keys() != expected.keys() or len(outputs) != len(state["outputs"]):
        return None
    for name, head in outputs.items():
        signal = head["signal"]
        workspace = head.get("workspace")
        if not (head["presented_frame"] is not None and workspace and workspace["mode"] == "idle" and
                head["driver"] == "vkms" and head["scale"] == expected[name] and
                (head["width"], head["height"], head["refresh_mhz"]) == DEFAULT_TIMING and
                signal["settled"] and signal["requested"] == signal["presented"] == "sdr" and
                signal["format"] == "XR24"):
            return None
    return outputs


def heads(expected):
    return wait_for(lambda: confirmed(expected))
