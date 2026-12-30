"""Observe the tty session using only the public CLI and two Wayland clients."""

import json
import os
import pwd
import stat
import tomllib
from contextlib import contextmanager
from functools import cache
from pathlib import Path
from select import select
from subprocess import PIPE, Popen, check_output, run
from time import monotonic, sleep


RUNTIME = Path("/run/user/1000")
DISPLAY = "yambaru-0"
LOG = RUNTIME / "yambaru.log"
INSTALLED_PID = RUNTIME / "installed.pid"
# One foreground tty session at a time. Check the active mode and scale
# on every generation, including after VKMS hotplug and VT switches.
DEFAULT_TIMING = (1280, 720, 60000)
expected_scale = 1
expected_timing = DEFAULT_TIMING
expected_fallback = None
expected_rotation = 0


def pilot():
    user = pwd.getpwnam("pilot")
    assert user.pw_uid == 1000
    return dict(
        user=user.pw_uid, group=user.pw_gid, extra_groups=[], cwd=user.pw_dir,
        env=dict(PATH=os.environ["PATH"], HOME=user.pw_dir, USER=user.pw_name,
                 XDG_RUNTIME_DIR=str(RUNTIME), WAYLAND_DISPLAY=DISPLAY,
                 LANG="en_US.UTF-8"),
    )


def check_login():
    pid = int((RUNTIME / "yambaru.pid").read_text())
    process = Path(f"/proc/{pid}")
    assert process.stat().st_uid == 1000
    assert (process / "fd/0").readlink() == Path("/dev/tty1")
    session = (RUNTIME / "tty-session").read_text().strip()
    fields = check_output(["loginctl", "show-session", session], text=True)
    print(fields)
    assert {"Name=pilot", "Seat=seat0", "TTY=tty1", "Active=yes"}.issubset(
        fields.splitlines())


def reload_profile(settings, *, valid=True):
    # Write, rename and signal as the user who owns this tty session.
    offset = LOG.stat().st_size
    run(["sh", "-eu", "-c", """
        cd "$XDG_RUNTIME_DIR"
        cat output.toml - > pads.new
        mv pads.new pads.toml
        kill -HUP "$(cat yambaru.pid)"
    """], input=settings, text=True, check=True, **pilot())
    result = "accepted" if valid else "rejected"
    line = diagnostic(offset, "yambaru: config reload ")
    assert f"yambaru: config reload {result}" in line, line


def diagnostic(offset, prefix, path=LOG):
    deadline = monotonic() + 5
    with path.open() as stream:
        stream.seek(offset)
        while monotonic() < deadline:
            line = stream.readline()
            if not line:
                sleep(0.01)
            elif prefix in line:
                return line
        raise TimeoutError(prefix)


def reject_export():
    # The stock Pixman path cannot export a separately composed SDR scene.
    offset = LOG.stat().st_size
    run(["sh", "-eu", "-c", 'kill -USR1 "$(cat "$XDG_RUNTIME_DIR/yambaru.pid")"'],
        check=True, **pilot())
    line = diagnostic(offset, "yambaru: SDR export ")
    assert "yambaru: SDR export failed: " in line and "SDR export requires a GPU session" in line, line
    assert not list(RUNTIME.glob("yambaru-sdr-*.png"))


def profile(native):
    pad, = native["pads"]
    assert pad["name"] == "Yambaru Touchpad", pad
    assert pad["native_drag"] and pad["drag_requested"], pad
    assert pad["tap"] and pad["tap_requested"], pad
    assert pad["acceleration"] == "yambaru" and pad["speed"] == 0.1, pad
    assert pad["resolution_x"] == 31 and pad["resolution_source"] == "device"
    return pad["id"]


@cache
def requested_mode():
    # The login's base output profile stays fixed across input reloads.
    config = tomllib.loads((RUNTIME / "output.toml").read_text())
    output, = config["outputs"].values()
    return output["mode"]


def check_signal(output):
    signal = output["signal"]
    assert signal["requested"] == requested_mode() and signal["target"] == "sdr", output
    assert signal["sdr_white_nits"] == 203, output
    assert signal["link_bpc"] is None and signal["peak_nits"] is None, output
    if output["presented_frame"] is None:
        assert signal["settled"] is False, output
        assert signal["presented"] is None and signal["format"] is None, output
    else:
        assert signal["settled"] is True, output
        assert signal["presented"] == "sdr" and signal["format"] == "XR24", output
        reason = None if requested_mode() == "sdr" else "edid"
        assert signal["fallback_reason"] == reason and signal["errno"] is None, output


def snapshot(ready=lambda n: True):
    deadline = monotonic() + 8
    while True:
        reply = json.loads(check_output(["yam", "snapshot"], timeout=3, **pilot()))
        assert reply["type"] == "snapshot", reply
        native = reply["native"]
        assert "output" not in native and isinstance(native["outputs"], list), native
        for output in native["outputs"]:
            check_signal(output)
        if ready(native):
            print("revision", reply["revision"], native)
            return native
        if monotonic() >= deadline:
            raise TimeoutError(reply)
        sleep(0.01)


def seat(ready=lambda s: True):
    return snapshot(lambda n: ready(n["seat"]))["seat"]


def vkms_port():
    port, = Path("/sys/bus/faux/devices/vkms/drm").glob("card*/card*-Virtual-*/status")
    return port


def scanout():
    # Only the disposable guest's VKMS head. Compare the actual display,
    # including content omitted from captures. Never log sampled checksums.
    minor = vkms_port().parent.parent.name.removeprefix("card")
    assert minor.isdecimal()
    crc = Path("/sys/kernel/debug/dri") / minor / "crtc-0/crc"
    (crc / "control").write_text("auto\n")
    # Open after the confirmed flip. Closing data stops the VKMS sampler.
    with (crc / "data").open("rb", buffering=0) as data:
        previous = None
        deadline = monotonic() + 3
        while (remaining := deadline - monotonic()) > 0 and select([data], [], [], remaining)[0]:
            sample = data.read(128).split()[1:]  # discard vblank number
            assert sample
            if previous == sample:
                return sample
            previous = sample
        raise TimeoutError("no stable VKMS scanout")


def installed_ready():
    try:
        marker = INSTALLED_PID.lstat()
    except FileNotFoundError:
        return False
    return (stat.S_ISREG(marker.st_mode) and
            os.path.samestat(marker, (RUNTIME / "yambaru.pid").lstat()))


def start(*, export=True, scale=1, timing=DEFAULT_TIMING, fallback=None, rotation=0):
    global expected_scale, expected_timing, expected_fallback, expected_rotation
    expected_scale = scale
    expected_rotation = rotation
    expected_timing = timing
    expected_fallback = fallback
    port = vkms_port()
    assert not port.with_name("edid").read_bytes(), "expected VKMS without EDID"
    connector = port.parent.name.split("-", 1)[1]
    installed = Path("/etc/session-test/yambaru.desktop").is_file()
    if installed:
        # Retire any prior login before releasing the next Exec. Its sockets
        # can appear before the tty supervisor publishes the new child PID.
        INSTALLED_PID.unlink(missing_ok=True)
    Path("/run/start-yambaru").write_text(connector + "\n")
    deadline = monotonic() + 15
    while not ((RUNTIME / "yambaru.sock").is_socket() and
               (RUNTIME / DISPLAY).is_socket() and
               (not installed or installed_ready())):
        if monotonic() >= deadline:
            raise TimeoutError("installed PID and native sockets" if installed else "native sockets")
        sleep(0.02)
    check_login()
    head = wait_for_head()
    assert head["connector"] == connector, head
    if export:
        reject_export()
    return head["presented_frame"]


def single_head(native):
    output, = native["outputs"]
    assert output["driver"] == "vkms" and output["scale"] == expected_scale, output
    assert output["connector"].startswith("Virtual-"), output
    assert (output["width"], output["height"], output["refresh_mhz"]) == expected_timing, output
    assert output.get("timing_fallback") == expected_fallback, output
    assert output["rotation"] == expected_rotation, output
    return output


def presented(native, after=None):
    if not native["active"] or native["outputs"] == []:
        return False
    frame = single_head(native)["presented_frame"]
    return frame is not None and (after is None or frame > after)


def check_head(state, old=None):
    output = single_head(state)
    if old is not None:
        assert output["connector"] == old["connector"], output
        assert output["generation"] > old["generation"], output
        assert output["presented_frame"] > old["presented_frame"], output
    profile(state)
    return output


def wait_for_head(old=None):
    state = snapshot(lambda n: n["pads"] and presented(n))
    return check_head(state, old)


def lifecycle():
    # Force only the test guest's VKMS connector, never QEMU's boot GPU.
    port = vkms_port()
    current = wait_for_head()
    for status in ("off", "detect"):
        port.write_text(status + "\n")
        run(["udevadm", "trigger", "--action=change", "--subsystem-match=drm"],
            check=True)
        if status == "off":
            snapshot(lambda n: n["active"] and n["outputs"] == [])
    current = wait_for_head(current)
    run(["chvt", "2"], check=True)
    snapshot(lambda n: not n["active"] and n["outputs"] == [] and not n["pads"])
    run(["chvt", "1"], check=True)
    wait_for_head(current)
    check_login()


class Clients:
    def __init__(self, process):
        self.process = process
        self.pending = b""
        self.events = []
        # Mode changes clear the local trace, not gesture subscription history.
        self.gestures = []

    def read(self, deadline):
        fd = self.process.stdout.fileno()
        while b"\n" not in self.pending:
            if not select([fd], [], [], max(0, deadline - monotonic()))[0]:
                raise TimeoutError(self.events[-5:])
            chunk = os.read(fd, 4096)
            if not chunk:
                raise EOFError(self.process.poll())
            self.pending += chunk
        line, _, self.pending = self.pending.partition(b"\n")
        event = json.loads(line)
        print("client", event)
        self.events.append(event)
        if event["event"] == "gesture":
            self.gestures.append(event)
        return event

    def wait(self, name, **fields):
        deadline = monotonic() + 8
        while monotonic() < deadline:
            event = self.read(deadline)
            if event["event"] == name and fields.items() <= event.items():
                return event
        raise TimeoutError((name, fields))

    def send(self, line):
        self.process.stdin.write(line.encode() + b"\n")
        self.process.stdin.flush()

    def sync(self):
        self.send("sync")
        self.wait("synced")

    def mode(self, name):
        self.send(name)
        self.wait("mode", mode=name)
        self.events.clear()

    def all(self, name):
        return [ev for ev in self.events if ev["event"] == name]

    def one(self, name, client):
        event, = self.all(name)
        assert event["client"] == client, event
        return event


@contextmanager
def clients(*, gestures=False, devices=False):
    command = ["yambaru-native-clients", str(RUNTIME / DISPLAY)]
    if gestures:
        command.append("--gestures")
    if devices:
        command.append("--devices")
    with Popen(command, stdin=PIPE, stdout=PIPE, **pilot()) as process:
        try:
            pair = Clients(process)
            pair.wait("ready")
            yield pair
            pair.send("quit")
            assert process.wait(timeout=5) == 0
        finally:
            if process.poll() is None:
                process.kill()
