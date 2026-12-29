"""Exercise the packaged operator inside the disposable NixOS guest only."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
from select import select
from signal import SIGTERM
from subprocess import PIPE, Popen, check_output, run
from time import monotonic, sleep

from devices import check_pad, touchpad, vkms_node
from session import DISPLAY, RUNTIME, pilot


ACTIVE_TTY = Path("/sys/class/tty/tty0/active")
BUSY = (1, "", "yambaru-native-smoke: busy\n")
CONTROL = RUNTIME / "yambaru-native-smoke.sock"
DESKTOP_PROOF = "PASS desktop: workspace and focused foot presented across reloads."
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


def active_session():
    return check_output(
        ["loginctl", "show-seat", "seat0", "-p", "ActiveSession", "--value"], text=True, timeout=2
    ).strip()


def desktop():
    identity = login(7, "wayland")
    active = active_session()
    assert active == identity[0], (active, identity)
    assert ACTIVE_TTY.read_text().strip() == "tty7"
    assert "wl_compositor" in check_output(["wayland-info"], text=True, timeout=3, **pilot())
    return identity, WAYLAND.stat().st_ino


@contextmanager
def seat_returns(operator_id, desktop_id):
    # logind v262.2 seat_set_active notifies the departing session immediately.
    # Seat.ActiveSession and the incoming Active=true can lag uaccess updates
    # and miss the entire desktop interval between the two trials.
    service = "org.freedesktop.login1"
    sessions = {}
    for session in (desktop_id, operator_id):
        reply = check_output([
            "busctl", "--system", "--json=short", "call", service, "/org/freedesktop/login1",
            service + ".Manager", "GetSession", "s", session,
        ], timeout=2)
        session_path, = json.loads(reply)["data"]
        sessions[session_path] = session
    assert len(sessions) == 2, sessions
    match = f"type='signal',sender='{service}',interface='org.freedesktop.DBus.Properties'"
    path = "/org/yambaru/Test"
    marker = "org.yambaru.Test"
    command = [
        "stdbuf", "-oL", "busctl", "--system", "--json=short", "monitor",
        *(f"--match={match},path='{obj}',member='PropertiesChanged',arg0='{service}.Session'"
          for obj in sessions),
        f"--match=type='signal',path='{path}',interface='{marker}',member='Barrier'",
    ]
    phase = 0
    pending = b""

    def transitions(trials):
        nonlocal phase, pending
        phase += 1
        token = f"{os.getpid()}:{phase}"
        expected = [desktop_id, operator_id] * trials
        departures = []
        trace = []
        sent = False
        deadline = monotonic() + 4
        while monotonic() < deadline:
            # The caller already checked the terminal desktop. Drain every
            # preceding change, including extras, up to this phase's marker.
            if not sent:
                run(
                    ["busctl", "--system", "emit", path, marker, "Barrier", "s", token],
                    check=True, timeout=2,
                )
                sent = True
            if b"\n" not in pending:
                if not select([monitor.stdout], [], [], 0.1)[0]:
                    if not trials:
                        sent = False
                    continue
                chunk = os.read(monitor.stdout.fileno(), 8192)
                if not chunk:
                    raise RuntimeError("guest seat monitor exited")
                pending += chunk
                continue
            line, _, pending = pending.partition(b"\n")
            event = json.loads(line)
            if event.get("member") == "Barrier":
                if event["payload"]["data"] == [token]:
                    print(f"Session departures: {departures}; expected: {expected}")
                    assert departures == expected, (departures, expected, trace)
                    return
            elif event.get("member") == "PropertiesChanged":
                session = sessions[event["path"]]
                _, properties, invalidated = event["payload"]["data"]
                active = properties.get("Active", {}).get("data")
                trace.append((monotonic(), event["sender"], event.get("cookie"), session, active, invalidated))
                if active is False:
                    departures.append(session)
        raise TimeoutError(f"missing seat barrier: {trace}, expected departures {expected}")

    with Popen(command, stdout=PIPE, bufsize=0) as monitor:
        try:
            transitions(0)
            yield transitions
        finally:
            monitor.terminate()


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
def padless_trial(action, *, after_disconnect=False):
    deadline = monotonic() + 10
    while monotonic() < deadline:
        with Popen(["yambaru-native-smoke", action], stdout=PIPE, stderr=PIPE, text=True, **pilot()) as caller:
            try:
                if wait_for_flip(caller, deadline):
                    yield caller
                    return
                # The old worker restores the seat just before it retires.
                output, error = caller.communicate()
                if not after_disconnect or (caller.returncode, output, error) != BUSY:
                    raise AssertionError(f"{action} exited before the first padless flip: {output}{error}")
            finally:
                if caller.poll() is None:
                    caller.terminate()
        sleep(0.05)
    raise TimeoutError("abandoned trial did not retire")


@contextmanager
def internal_pad():
    with touchpad() as pad:
        run(["udevadm", "wait", "--initialized=yes", "--timeout=10", pad.device.path], check=True)
        check_pad(pad, "internal")
        yield pad


def check_trial(lines, connector, display_only, expect_desktop):
    display, scope, pad, *proof, gestures = lines
    assert proof == ([DESKTOP_PROOF] if expect_desktop else []), lines
    match = re.fullmatch(
        r"PASS vkms (Virtual-\d+) \d+x\d+@[\d.]+Hz SDR XR24 frames=\[([\d, ]+)\]; foot focused\.", display
    )
    assert match and match[1] == connector, (display, connector)
    assert scope == "Virtual display only; no physical scanout tested."
    assert gestures == "No physical gestures tested."
    frames = [int(n) for n in match[2].split(", ")]
    assert frames[0] > 0 and frames == sorted(set(frames))
    if display_only:
        assert len(frames) == 3 and pad == "SKIP touchpad profile: no touchpad detected."
    else:
        assert len(frames) == 5
        assert re.fullmatch(r"PASS pad \d+ 31 counts/mm yambaru speed=0\.1; native drag enabled; tap on/off/on\.", pad)


def check_report(report, connector, *, display_only=False, pair=False, expect_desktop=False):
    print(report)
    lines = report.splitlines()
    if pair:
        assert lines[0] == "Trial 1/2" and lines[-1] == "PASS two trials; desktop restored after each.", report
        second = lines.index("Trial 2/2")
        trials = lines[1:second], lines[second + 1:-1]
    else:
        trials = (lines,)
    for trial in trials:
        check_trial(trial, connector, display_only, expect_desktop)


def check_busy(caller):
    for action in ("run", "verify"):
        assert ACTIVE_TTY.read_text().strip() == "tty4"
        other = run(["yambaru-native-smoke", action], capture_output=True, text=True, timeout=2, **pilot())
        assert (other.returncode, other.stdout, other.stderr) == BUSY, other
        assert caller.poll() is None and ACTIVE_TTY.read_text().strip() == "tty4"
        print(f"Concurrent {action} refused as busy; original trial retained tty4.")


def check_failed_pair(caller, reason):
    output, error = caller.communicate(timeout=20)
    assert caller.returncode == 1 and not output, (output, error)
    assert error.rstrip() == f"yambaru-native-smoke: error: Trial 1/2: {reason}", error
    print(error.strip())


def stop():
    stopped = check_output(["yambaru-native-smoke", "stop"], text=True, timeout=5, **pilot())
    assert stopped.strip() == "stopped", stopped


def require_pad_trials(original, connector, recovered):
    # The first real enumeration timeout must end verify without another VT trip.
    with padless_trial("verify") as missing:
        check_busy(missing)
        check_failed_pair(missing, "trial exited 1: Native smoke failed: initial: required touchpad not detected")
    recovered()

    # Disconnect only the caller while --require-pad is still waiting.
    with padless_trial("verify") as abandoned:
        abandoned.terminate()
        assert abandoned.wait(timeout=3) == -SIGTERM
    deadline = monotonic() + 8
    while active_session() != original[0][0]:
        if monotonic() >= deadline:
            raise TimeoutError("operator did not restore the desktop")
        sleep(0.05)
    recovered()
    print("Original desktop restored after caller disconnect.")

    # First run two independent requests, then require the same outcomes
    # under a single verify. Each sequence starts with no pad at scanout.
    for action in ("run", "verify"):
        pair = action == "verify"
        with padless_trial(action, after_disconnect=not pair) as first, internal_pad() as pad:
            report, error = first.communicate(timeout=100 if pair else 50)
            assert first.returncode == 0 and not error, (report, error)
            check_report(report, connector, pair=pair)
            recovered(pad, trials=2 if pair else 1)
            if not pair:
                repeated = check_output(["yambaru-native-smoke", "run"], text=True, timeout=50, **pilot())
                check_report(repeated, connector)
                recovered(pad)

    with padless_trial("verify") as interrupted:
        stop()
        check_failed_pair(interrupted, "trial cancelled")


def main():
    parser = argparse.ArgumentParser()
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--display-only", action="store_true")
    mode.add_argument("--desktop", action="store_true")
    mode.add_argument("--cadence", action="store_true")
    args = parser.parse_args()
    card = vkms_node()
    status, = (Path("/sys/class/drm") / card.name).glob(f"{card.name}-Virtual-*/status")
    assert status.read_text().strip() == "connected", status
    connector = status.parent.name.removeprefix(f"{card.name}-")
    original = desktop()
    operator = login(4, "tty")
    assert CONTROL.is_socket() and CONTROL.stat().st_mode & 0o777 == 0o600

    endpoint = CONTROL.stat().st_ino

    def recovered(pad=None, *, trials=1):
        assert desktop() == original
        assert login(4, "tty") == operator
        assert CONTROL.is_socket() and CONTROL.stat().st_ino == endpoint
        returns(trials)
        check_released(card, pad)

    def verify(pad=None):
        # PAM puts the operator and its descendants in one session scope.
        # Even a surviving client without a device fd must fail this check.
        group = (operator[1] / "cgroup").read_text().strip()
        members = Path("/sys/fs/cgroup") / group.removeprefix("0::/") / "cgroup.procs"
        before = set(members.read_text().split())
        assert operator[1].name in before, (group, before)
        action = "desktop-verify" if args.desktop else "verify"
        pair = check_output(["yambaru-native-smoke", action], text=True, timeout=100, **pilot())
        check_report(pair, connector, display_only=args.display_only, pair=True, expect_desktop=args.desktop)
        recovered(pad, trials=2)
        orphans = set(members.read_text().split()) - before
        assert not orphans, orphans
        stop()

    with seat_returns(operator[0], original[0][0]) as returns:
        if not args.desktop and not args.cadence:
            refused = run(
                ["yambaru-native-smoke", "desktop-verify"], capture_output=True, text=True, timeout=3, **pilot()
            )
            assert refused.returncode == 1 and not refused.stdout, refused
            assert refused.stderr == "yambaru-native-smoke: desktop-verify requires arm --desktop\n", refused
            recovered(trials=0)
            print(f"{refused.stderr.strip()}; no session departure.")
        if args.cadence:
            refused = run(["yambaru-native-smoke", "run"], capture_output=True, text=True, timeout=3, **pilot())
            assert refused.returncode == 1 and not refused.stdout, refused
            assert "armed for cadence only" in refused.stderr, refused
            recovered(trials=0)
            report = check_output(["yambaru-native-smoke", "cadence"], text=True, timeout=50, **pilot())
            print(report)
            head, small, full, scope, result = report.splitlines()
            assert head.startswith(f"vkms {connector} ") and "scale=1.7 backend=pixman source=wl_callback transport=shm " in head, head
            samples = 0
            for name, line in (("small", small), ("full", full)):
                assert line.startswith(name + ": "), line
                timing = dict(field.split("=") for field in line.split()[1:])
                assert int(timing["samples"]) >= 16 and float(timing["fps"]) > 0, timing
                assert 0 < int(timing["median_us"]) <= int(timing["p99_us"]), timing
                samples += int(timing["samples"])
            # The receipt must follow both workloads, not just the first map.
            measured = re.search(r" frames=(\d+)->(\d+) fps=(\d+) last_frame_us=(\d+)$", head)
            assert measured, head
            first, last, fps, interval = map(int, measured.groups())
            assert last - first >= samples and fps > 0 and interval > 0, head
            assert scope == "Virtual display only; no physical scanout tested."
            assert result == "PASS cadence: small and full presented."
            recovered()
            stop()
        elif args.desktop:
            with internal_pad() as pad:
                verify(pad)
        elif args.display_only:
            report = check_output(["yambaru-native-smoke", "run"], text=True, timeout=50, **pilot())
            check_report(report, connector, display_only=True)
            recovered()
            verify()
        else:
            require_pad_trials(original, connector, recovered)
            assert desktop() == original
            returns(1)
    deadline = monotonic() + 5
    while CONTROL.exists() or operator[1].exists():
        if monotonic() >= deadline:
            raise TimeoutError("operator did not disarm")
        sleep(0.05)
    for action in ("run", "verify", "desktop-verify", "cadence"):
        missing = run(["yambaru-native-smoke", action], text=True, capture_output=True, timeout=3, **pilot())
        assert missing.returncode != 0 and not missing.stdout and "No such file or directory" in missing.stderr, missing
    assert desktop() == original
    check_released(card)
    print("Operator stopped; run and verify refused and the original Wayland login survived.")


if __name__ == "__main__":
    main()
