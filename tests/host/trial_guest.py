"""Exercise the installed spare-VT trial only in the disposable VKMS guest."""

from contextlib import contextmanager
import ctypes
import json
import os
from pathlib import Path
import select
import signal
import socket
import stat
import struct
from subprocess import DEVNULL, PIPE, Popen, check_output, run
import sys
from time import monotonic, sleep, time

from evdev import ecodes as e

from desktop import KEYS, chord
from devices import vkms_node
from guest import ACTIVE_TTY, active_session, check_released, desktop, login
from native import console_chord, devices
from session import DISPLAY, RUNTIME, pilot, scanout, vkms_port
from smoke import desktop_receipt, initial_wait


PREFIX = "yambaru-trial-"
WAITING = "Waiting on tty4; tty7 stays active."


def wait_for(label, observe, timeout=15):
    deadline = monotonic() + timeout
    while monotonic() < deadline:
        if result := observe():
            return result
        sleep(0.03)
    raise TimeoutError(label)


def sessions():
    return check_output(
        ["loginctl", "show-seat", "seat0", "-p", "Sessions", "--value"], text=True, timeout=2
    ).split()


@contextmanager
def untouched(card):
    # Watch from before PAM starts, including short-lived opens, directories
    # and round trips to another VT that an end-of-phase snapshot would miss.
    libc = ctypes.CDLL(None, use_errno=True)
    events = libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC)
    assert events >= 0
    try:
        assert libc.inotify_add_watch(events, bytes(card), 0x20) >= 0  # IN_OPEN
        assert libc.inotify_add_watch(events, bytes(RUNTIME), 0x180) >= 0  # CREATE | MOVED_TO
        with ACTIVE_TTY.open() as tty:
            poll = select.poll()
            poll.register(tty, select.POLLPRI)
            assert tty.read().strip() == "tty7"
            yield
            assert not poll.poll(0), "foreground VT changed before activation"
        while select.select([events], [], [], 0)[0]:
            data = os.read(events, 65536)
            offset = 0
            while offset < len(data):
                _, mask, _, size = struct.unpack_from("iIII", data, offset)
                offset += 16
                assert not mask & 0x4020, "VKMS opened or inotify overflowed"
                assert not data[offset:offset + size].startswith(PREFIX.encode()), "early trial runtime"
                offset += size
    finally:
        os.close(events)


def waiting(unit, original, card, *options):
    service = Popen([
        "systemd-run", "--quiet", "--wait", f"--unit={unit}", "--collect", "--service-type=exec", "--uid=pilot",
        "-p", "PAMName=login", "--setenv=XDG_SESSION_TYPE=tty", "-p", "NoNewPrivileges=yes",
        "-p", "TTYPath=/dev/tty4", "-p", "TTYReset=yes", "-p", "StandardInput=tty",
        "-p", "StandardOutput=journal", "-p", "StandardError=journal", "-p", "TimeoutStartSec=10s",
        "/run/current-system/sw/bin/yambaru-native-trial", "--vkms", "--scale", "1.5", *options,
    ], stdin=DEVNULL, stdout=DEVNULL, stderr=DEVNULL)

    def launched():
        assert service.poll() is None, "launcher exited before readiness"
        pid = run(["systemctl", "show", unit, "-p", "MainPID", "--value"], text=True,
                  capture_output=True, timeout=2).stdout.strip()
        if pid.isdecimal() and int(pid) > 1:
            return pid

    pid = wait_for("PAM login leader", launched)

    def ready():
        assert service.poll() is None, "launcher exited instead of waiting"
        return WAITING in journal(pid)

    wait_for("trial waiting on tty4", ready)
    session, leader = login(4, "tty")
    assert leader.name == pid and desktop() == original
    assert not list(RUNTIME.glob(PREFIX + "*"))
    check_released(card)
    group = (leader / "cgroup").read_text().strip().removeprefix("0::/")
    members = Path("/sys/fs/cgroup") / group / "cgroup.procs"
    assert pid in members.read_text().split()
    return session, service, leader, members


def journal(pid):
    return check_output(["journalctl", "-b", "--quiet", "--no-pager", "-o", "cat", f"_PID={pid}"],
                        text=True, timeout=2).splitlines()


def activate(session, vt):
    # This is the operator's manual selection, only inside the disposable VM.
    run(["loginctl", "activate", session], check=True, timeout=5)
    wait_for("manual switch", lambda: active_session() == session and ACTIVE_TTY.read_text().strip() == vt)


def retired(original, card, service, leader, members, *, message=None, failed=False, away=False):
    status = service.wait(timeout=25)
    assert status == (1 if failed else 0), (status, journal(leader.name))
    home = original[0][0]
    if message:
        wait_for(message, lambda: message in journal(leader.name))
    wait_for("trial login and scope closed", lambda: not leader.exists() and not members.exists()
             and sessions() == [home])
    assert not list(RUNTIME.glob(PREFIX + "*"))
    check_released(card)
    if away:
        # The operator chose neither login. Only the test driver may now
        # select tty7, after proving the launcher did not override tty3.
        assert ACTIVE_TTY.read_text().strip() == "tty3" and active_session() != home
        activate(home, "tty7")
    assert desktop() == original


def send(process, sig):
    fd = os.pidfd_open(int(process.name))
    try:
        assert process.stat().st_uid == 1000
        signal.pidfd_send_signal(fd, sig)
    finally:
        os.close(fd)


def private_runtime():
    paths = list(RUNTIME.glob(PREFIX + "*"))
    if paths:
        root, = paths
        info = root.lstat()
        assert stat.S_ISDIR(info.st_mode) and stat.S_IMODE(info.st_mode) == 0o700 and info.st_uid == 1000
        if (root / DISPLAY).is_socket() and (root / "yambaru.sock").is_socket():
            return root


def client(members, root, name):
    for pid in members.read_text().split():
        process = Path("/proc") / pid
        try:
            binary = (process / "exe").readlink().name.lstrip(".").removesuffix("-wrapped")
        except FileNotFoundError:
            continue
        if binary != name:
            continue
        if name == "yam" and (process / "cmdline").read_bytes().split(b"\0")[1:2] != [b"waybar"]:
            continue
        env = (process / "environ").read_bytes().split(b"\0")
        assert process.stat().st_uid == 1000
        assert b"HOME=" + bytes(root) in env and b"XDG_RUNTIME_DIR=" + bytes(root) in env
        return process


def exercise(members, keyboard, mouse, leader, *, departure):
    root = wait_for("private trial sockets", private_runtime)
    connector = vkms_port().parent.name.split("-", 1)[1]
    user = pilot()
    user["cwd"] = root
    user["env"].update(HOME=str(root), XDG_RUNTIME_DIR=str(root))

    def query(command):
        return json.loads(check_output(["yam", command], timeout=3, **user))

    def view(after=0, previous=None):
        snapshot = query("snapshot")
        native = snapshot["native"]
        if initial_wait(native, False):
            return None
        head, = native["outputs"]
        assert head["driver"] == "vkms" and head["scale"] == 1.5
        assert head["connector"] == connector
        assert head["signal"]["presented"] == "sdr" and head["signal"]["format"] == "XR24"
        frame = head["presented_frame"]
        seat = native["seat"]
        if frame <= after or seat["keys_down"] or (seat["focus"] is None) != (previous is None):
            return None
        if not head.get("workspace") or head["workspace"]["mode"] != "idle":
            return None
        receipt = desktop_receipt(snapshot, query("desktop"), previous)
        if receipt:
            return frame, receipt, seat["pointer"]

    def running(name):
        return wait_for(name, lambda: client(members, root, name))

    def current_wallpaper():
        result = run(["wpaperctl", "get-wallpaper", connector], timeout=2,
                     text=True, capture_output=True, **user)
        return result.returncode == 0 and str(root / "mountains.png") in result.stdout

    wait_for("wpaperd selected the generated image", current_wallpaper)
    wait_for("initial confirmed desktop", view)
    # A package wrapper can already have the target executable's name
    # while execve is replacing its environment. Require the live service
    # on the private runtime before inspecting the process and its HOME.
    server = running("yambaru")
    wallpaper = running("wpaperd")
    status = running("yam")
    bar = running("waybar")
    if departure in ("stalled", "crash", "timed", "away"):
        wait_for("supervised desktop", lambda: "Trial desktop ready." in journal(leader.name))
        if departure == "stalled":
            send(server, signal.SIGSTOP)
        elif departure == "crash":
            send(server, signal.SIGKILL)
        elif departure == "away":
            run(["chvt", "3"], check=True, timeout=5)
        return
    # Keep the cursor off the bar and stop moving it before comparing frames.
    motions = query("snapshot")["native"]["seat"]["motions"]
    mouse.write(e.EV_REL, e.REL_Y, 4000)
    mouse.syn()
    wait_for("pointer motion", lambda: query("snapshot")["native"]["seat"]["motions"] > motions)
    frame, empty, pointer = wait_for("empty workspace", view)
    assert pointer[1] > 64 and not client(members, root, "foot")

    def open_terminal(after):
        chord(keyboard, e.KEY_ENTER)
        wait_for("displayed focused foot", lambda: view(after, empty))
        assert bar.exists() and wallpaper.exists() and status.exists()
        return running("foot")

    if departure == "keys":
        open_terminal(frame)
        console_chord(keyboard, e.KEY_F7)
        return

    def picture(after, previous=None):
        state = view(after)
        if not state:
            return None
        current, _, position = state
        assert position == pointer
        pixels = scanout()
        if pixels == previous or scanout() != pixels:
            return None
        final = view(after)
        if final and final[0] >= current and final[2] == pointer:
            return final[0], pixels

    frame, both = wait_for("settled desktop", lambda: picture(frame - 1))
    if departure == "unplug":
        vkms_port().write_text("off\n")
        run(["udevadm", "trigger", "--action=change", "--subsystem-match=drm"], check=True, timeout=5)
        return
    if departure == "switch":
        # Withdraw each program independently. Remove the minute clock first.
        send(bar, signal.SIGINT)
        frame, background = wait_for("Waybar withdrawn", lambda: not bar.exists() and picture(frame, both))
        assert current_wallpaper()
        send(wallpaper, signal.SIGTERM)
        _, bare = wait_for("wallpaper withdrawn", lambda: not wallpaper.exists() and picture(frame, background))
        assert bare != both and server.exists()
        print("PASS trial: Waybar and the selected wallpaper independently changed scanout.")
        return

    # The only thing that changes on this empty display is the custom label.
    # Confirm the running pipe wrote an update, check its public JSON and
    # require different stable pixels in the same clock minute.
    def label(layout):
        head, = query("desktop")["state"]["outputs"]
        if head["displayed"]["layout"] != layout:
            return False
        with Popen(["yam", "waybar", "--output", connector], stdout=PIPE, **user) as feed:
            try:
                assert select.select([feed.stdout], [], [], 3)[0]
                return json.loads(feed.stdout.readline())["text"] == f"1 {layout}"
            finally:
                feed.terminate()

    def written():
        io = dict(line.split(": ") for line in (status / "io").read_text().splitlines())
        return int(io["wchar"])

    wait_for("initial Waybar label", lambda: written() and label("scroll"))
    same_minute = False
    for layout in ("master-stack", "scroll"):
        before = written()
        minute = int(time() // 60)
        chord(keyboard, e.KEY_SPACE)
        wait_for("Waybar layout", lambda: written() > before and label(layout))
        frame, changed = wait_for("visible layout label", lambda: picture(frame, both))
        same_minute |= minute == int(time() // 60)
        both = changed
    assert same_minute
    print("PASS trial: a layout change on an empty desktop updated the rendered Waybar status.")

    foot = open_terminal(frame)
    print("PASS trial: empty desktop and focused foot on VKMS at 1.5.")
    # A detached client which cannot react to Wayland EOF must not keep the
    # login or any inherited trial descendants alive after the operator quits.
    send(foot, signal.SIGSTOP)
    send(wallpaper, signal.SIGSTOP)
    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_Q)


def main():
    if sys.argv[1:] != ["--disposable-vm"] or os.getuid() != 0 or not vkms_port().is_file():
        raise SystemExit("requires the disposable Yambaru VKMS guest")
    card = vkms_node()
    original = desktop()
    assert sessions() == [original[0][0]]
    # A control socket from a different login is not authorization. The
    # dedicated trial must neither connect to it nor remove it on exit.
    path = RUNTIME / "yambaru-native-smoke.sock"
    with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as other, untouched(card):
        other.bind(str(path))
        os.chown(path, 1000, -1)
        other.listen()
        _, service, leader, members = waiting("trial-cancel", original, card)
        send(leader, signal.SIGTERM)
        retired(original, card, service, leader, members)
        assert path.is_socket() and not select.select([other], [], [], 0)[0]
        path.unlink()
    print("PASS trial: cancellation kept tty7 active, VKMS and the other socket untouched.")
    departures = {
        "switch": "Trial VT changed.",
        "keys": "Trial VT changed.",
        "away": "Trial VT changed.",
        "quit": "Trial desktop exited normally.",
        "crash": "yambaru-native-trial: trial desktop exited -9",
        "stalled": "yambaru-native-trial: trial timed out: no snapshot reply",
        "timed": "Trial duration reached.",
        "unplug": "Trial display disconnected.",
    }
    with devices(keys=KEYS) as (keyboard, mouse):
        for departure, message in departures.items():
            options = ("--duration", "6") if departure == "timed" else ()
            with untouched(card):
                session, service, leader, members = waiting(f"trial-{departure}", original, card, *options)
            selected = monotonic()
            activate(session, "tty4")
            exercise(members, keyboard, mouse, leader, departure=departure)
            if departure == "switch":
                activate(original[0][0], "tty7")
            retired(original, card, service, leader, members, message=message,
                    failed=departure in ("crash", "stalled"), away=departure == "away")
            if departure == "keys":
                assert "Returned to tty7." not in journal(leader.name)
            if departure == "timed":
                assert monotonic() - selected >= 6, "time spent waiting counted against the trial"
            print(f"PASS trial: {departure} preserved the original login and released VKMS.")


if __name__ == "__main__":
    main()
