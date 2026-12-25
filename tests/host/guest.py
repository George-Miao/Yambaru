"""Exercise the packaged operator inside the disposable NixOS guest only."""

import os
from pathlib import Path
import re
from subprocess import PIPE, check_output, run
from time import monotonic, sleep

from devices import check_pad, touchpad, vkms_node
from session import DISPLAY, RUNTIME, pilot


CONTROL = RUNTIME / "yambaru-native-smoke.sock"
WAYLAND = RUNTIME / DISPLAY


def login(tty, kind):
    sessions = check_output(
        ["loginctl", "show-seat", "seat0", "-p", "Sessions", "--value"], text=True
    )
    for session in sessions.split():
        properties = check_output(["loginctl", "show-session", session, "--all"], text=True)
        fields = dict(line.split("=", 1) for line in properties.splitlines())
        if fields.get("VTNr") != str(tty):
            continue
        assert fields["User"] == "1000" and fields["Type"] == kind, fields
        assert fields["Active"] == ("yes" if kind == "wayland" else "no"), fields
        assert fields["LockedHint"] == "no", fields
        leader = Path("/proc") / fields["Leader"]
        assert leader.stat().st_uid == 1000
        assert (leader / "fd/0").readlink() == Path(f"/dev/tty{tty}")
        return session, leader
    raise AssertionError(f"no {kind} login on tty{tty}: {sessions}")


def desktop():
    identity = login(7, "wayland")
    assert Path("/sys/class/tty/tty0/active").read_text().strip() == "tty7"
    assert "wl_compositor" in check_output(["wayland-info"], text=True, timeout=3, **pilot())
    return identity, WAYLAND.stat().st_ino


def check_released(card, pad):
    assert not list(RUNTIME.glob("smoke-*"))
    # UInput retains its own reader until the fixture is destroyed.
    reader = Path(f"/proc/{os.getpid()}/fd/{pad.device.fd}")
    devices = (card, Path(pad.device.path))
    for fd in Path("/proc").glob("[0-9]*/fd/*"):
        if fd == reader:
            continue
        try:
            target = fd.readlink()
        except FileNotFoundError:
            continue
        assert target not in devices, (fd, target)


def trial():
    report = check_output(["yambaru-native-smoke", "run"], text=True, timeout=50, **pilot())
    print(report)
    match = re.search(r"PASS vkms Virtual-\d+ .* SDR XR24 frames=\[([\d, ]+)\]; foot focused\.", report)
    assert match and "Virtual display only; no physical scanout tested." in report
    frames = [int(n) for n in match[1].split(", ")]
    assert len(frames) == 5 and frames[0] > 0 and frames == sorted(set(frames))
    assert re.search(r"PASS pad .* 31 counts/mm yambaru speed=0\.1; native drag enabled; tap on/off/on\.", report)


def main():
    card = vkms_node()
    original = desktop()
    operator = login(4, "tty")
    assert CONTROL.is_socket() and CONTROL.stat().st_mode & 0o777 == 0o600
    with touchpad() as pad:
        node = Path(pad.device.path)
        run(["udevadm", "wait", "--initialized=yes", "--timeout=10", node], check=True)
        check_pad(pad, "internal")
        for _ in range(2):
            trial()
            assert desktop() == original
            assert login(4, "tty") == operator
            check_released(card, pad)

    stopped = check_output(["yambaru-native-smoke", "stop"], text=True, timeout=5, **pilot())
    assert stopped.strip() == "stopped", stopped
    deadline = monotonic() + 5
    while CONTROL.exists() or operator[1].exists():
        if monotonic() >= deadline:
            raise TimeoutError("operator did not disarm")
        sleep(0.05)
    missing = run(["yambaru-native-smoke", "run"], text=True, stderr=PIPE, timeout=3, **pilot())
    assert missing.returncode != 0 and "No such file or directory" in missing.stderr, missing
    assert desktop() == original
    print("Operator stopped; a fresh run was refused and the original Wayland login survived.")


if __name__ == "__main__":
    main()
