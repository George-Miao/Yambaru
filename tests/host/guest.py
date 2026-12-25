"""Exercise the packaged operator inside the disposable NixOS guest only."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
from signal import SIGTERM
from subprocess import PIPE, Popen, check_output, run
from time import monotonic, sleep

from devices import check_pad, touchpad, vkms_node
from session import DISPLAY, RUNTIME, pilot


ACTIVE_TTY = Path("/sys/class/tty/tty0/active")
BUSY = (1, "", "yambaru-native-smoke: busy\n")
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
    assert ACTIVE_TTY.read_text().strip() == "tty7"
    assert "wl_compositor" in check_output(["wayland-info"], text=True, timeout=3, **pilot())
    return identity, WAYLAND.stat().st_ino


def check_released(card, pad=None):
    assert not list(RUNTIME.glob("smoke-*"))
    devices = {card}
    reader = None
    if pad is not None:
        # UInput retains its own reader until the fixture is destroyed.
        reader = Path(f"/proc/{os.getpid()}/fd/{pad.device.fd}")
        devices.add(Path(pad.device.path))
    for fd in Path("/proc").glob("[0-9]*/fd/*"):
        if fd == reader:
            continue
        try:
            target = fd.readlink()
        except FileNotFoundError:
            continue
        assert target not in devices, (fd, target)


def wait_for_flip(caller, deadline):
    # Wayland binds after the command socket starts accepting connections.
    while monotonic() < deadline:
        if caller.poll() is not None:
            return False
        for socket in RUNTIME.glob("smoke-*/native-smoke"):
            if not socket.is_socket() or not socket.with_name("yambaru.sock").is_socket():
                continue
            user = pilot()
            user["env"].update(XDG_RUNTIME_DIR=str(socket.parent), WAYLAND_DISPLAY="native-smoke")
            reply = check_output(["yam", "snapshot"], timeout=2, **user)
            state = json.loads(reply)["native"]
            assert state["pads"] == [], state
            if state["active"] and state["outputs"]:
                output, = state["outputs"]
                assert output["driver"] == "vkms", output
                if (output["presented_frame"] or 0) > 0:
                    print("VKMS flip before pad enumeration:", output["presented_frame"])
                    return True
        sleep(0.02)
    raise TimeoutError("no confirmed native frame before pad attachment")


@contextmanager
def padless_trial(*, after_disconnect=False):
    deadline = monotonic() + 10
    while monotonic() < deadline:
        with Popen(["yambaru-native-smoke", "run"], stdout=PIPE, stderr=PIPE, text=True, **pilot()) as caller:
            try:
                if wait_for_flip(caller, deadline):
                    yield caller
                    return
                # The old worker restores the seat just before it retires.
                output, error = caller.communicate()
                if not after_disconnect or (caller.returncode, output, error) != BUSY:
                    raise AssertionError(f"run exited before the first padless flip: {output}{error}")
            finally:
                if caller.poll() is None:
                    caller.terminate()
        sleep(0.05)
    raise TimeoutError("abandoned trial did not retire")


def check_report(report, *, display_only=False):
    print(report)
    match = re.search(r"PASS vkms Virtual-\d+ .* SDR XR24 frames=\[([\d, ]+)\]; foot focused\.", report)
    assert match and "Virtual display only; no physical scanout tested." in report
    frames = [int(n) for n in match[1].split(", ")]
    assert frames[0] > 0 and frames == sorted(set(frames))
    if display_only:
        assert len(frames) == 3 and "PASS pad" not in report
        assert "SKIP touchpad profile: no touchpad detected." in report.splitlines()
    else:
        assert len(frames) == 5 and "SKIP touchpad profile" not in report
        assert re.search(r"PASS pad .* 31 counts/mm yambaru speed=0\.1; native drag enabled; tap on/off/on\.", report)


def require_pad_trials(original, recovered):
    # Let the real enumeration deadline expire with a known-working display.
    with padless_trial() as missing:
        assert ACTIVE_TTY.read_text().strip() == "tty4"
        other = run(["yambaru-native-smoke", "run"], capture_output=True, text=True, timeout=2, **pilot())
        assert (other.returncode, other.stdout, other.stderr) == BUSY, other
        assert missing.poll() is None and ACTIVE_TTY.read_text().strip() == "tty4"
        print("Concurrent run refused as busy; original trial retained tty4.")
        output, error = missing.communicate(timeout=20)
        assert missing.returncode == 1 and not output and "PASS" not in error, (output, error)
        assert error.rstrip().endswith("Native smoke failed: initial: required touchpad not detected"), error
        print(error.strip())
    recovered()

    # Disconnect only the caller while --require-pad is still waiting.
    with padless_trial() as abandoned:
        abandoned.terminate()
        assert abandoned.wait(timeout=3) == -SIGTERM
    deadline = monotonic() + 8
    active = ["loginctl", "show-seat", "seat0", "-p", "ActiveSession", "--value"]
    while check_output(active, text=True, timeout=2).strip() != original[0][0]:
        if monotonic() >= deadline:
            raise TimeoutError("operator did not restore the desktop")
        sleep(0.05)
    recovered()
    print("Original desktop restored after caller disconnect.")

    # First enumerate the pad after scanout, then repeat with it already present.
    with padless_trial(after_disconnect=True) as first, touchpad() as pad:
        node = Path(pad.device.path)
        run(["udevadm", "wait", "--initialized=yes", "--timeout=10", node], check=True)
        check_pad(pad, "internal")
        report, error = first.communicate(timeout=50)
        assert first.returncode == 0, (report, error)
        check_report(report)
        recovered(pad)
        check_report(check_output(["yambaru-native-smoke", "run"], text=True, timeout=50, **pilot()))
        recovered(pad)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--display-only", action="store_true")
    args = parser.parse_args()
    card = vkms_node()
    original = desktop()
    operator = login(4, "tty")
    assert CONTROL.is_socket() and CONTROL.stat().st_mode & 0o777 == 0o600

    def recovered(pad=None):
        assert desktop() == original
        assert login(4, "tty") == operator
        check_released(card, pad)

    if args.display_only:
        report = check_output(["yambaru-native-smoke", "run"], text=True, timeout=50, **pilot())
        check_report(report, display_only=True)
        recovered()
    else:
        require_pad_trials(original, recovered)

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
