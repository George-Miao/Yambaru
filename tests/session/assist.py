"""Window-scoped registry access in the installed, offline VKMS login."""

from configparser import ConfigParser
from contextlib import contextmanager, redirect_stdout
import json
import os
from pathlib import Path
import re
import resource
from select import select
from subprocess import DEVNULL, Popen, check_output, run
import sys
import traceback

from evdev import ecodes as e

from cast import locked, shown
from desktop import KEYS, PID, chord, desktop, framed, terminal
from lock import inventory, wait_for
from login import CONFIG, INSTALLED, check_environment, publish_pid, request_reload
from native import devices, key
from pad import open_pad
from session import RUNTIME, pilot, seat, start, vkms_port


ROOT = RUNTIME / "assist-test"
PROFILE = ROOT / CONFIG
EVENTS = RUNTIME / "assist-events"
TARGET = "org.yambaru.AssistTest"
LOOKALIKE = TARGET.lower()


def require_guest():
    if not (__debug__ and Path(__file__).resolve().is_relative_to("/nix/store") and
            (INSTALLED / "assist-guest").samefile(__file__) and
            "yambaru.assist-test=1" in Path("/proc/cmdline").read_text().split() and
            Path("/run/start-yambaru").is_fifo() and
            (RUNTIME / "tty-session").stat().st_uid == 1000 and vkms_port().is_file() and
            not any(Path("/sys/class/net").glob("*/device"))):
        raise SystemExit("requires the disposable assist guest")
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def login(connector):
    assert os.getuid() == os.geteuid() == 1000 and os.ttyname(0) == "/dev/tty1"
    entry = ConfigParser(interpolation=None)
    entry.read(INSTALLED / "yambaru.desktop")
    command = entry["Desktop Entry"]["Exec"]
    assert Path(command).is_absolute()
    settings = (RUNTIME / "output.toml").read_text()
    assert connector in settings
    settings += f'''
[scene.window]
motion.reduced = true
[desktop]
ipc_reload = true
autostart = {json.dumps([terminal(TARGET)])}
'''
    PROFILE.parent.mkdir(parents=True)
    PROFILE.with_name("assist.toml").symlink_to(INSTALLED / "assist.toml")
    PROFILE.with_suffix(".removed").write_text(settings)
    enabled = 'include = ["assist.toml"]\n' + settings
    PROFILE.write_text(enabled)
    PROFILE.with_suffix(".restored").write_text(enabled)
    publish_pid(os.getpid())
    os.execve(command, [command], dict(os.environ, XDG_CONFIG_HOME=str(ROOT)))


def reload_profile(suffix):
    run(["mv", "-T", PROFILE.with_suffix(suffix), PROFILE], check=True, timeout=3, **pilot())
    request_reload()


def ordinary(events):
    # Roundtrip a fresh, unprivileged connection before checking for unexpected
    # launches. The FIFO keeps even an early exit or duplicate launch visible.
    info = check_output(["wayland-info"], text=True, stderr=DEVNULL, timeout=5, **pilot())
    assert "wl_seat" in info and "wl_compositor" in info
    assert "zwlr_virtual_pointer_manager_v1" not in info
    assert "zwp_virtual_keyboard_manager_v1" not in info
    # A public roundtrip does not serialize the separate launch worker.
    # Keep the prohibited state unchanged during this bounded observation.
    assert not select([events], [], [], 0.15)[0]


def trigger(keyboard, events, *, modifier_first=False):
    # Observe each edge on the guest seat. Neither the press nor releasing
    # just one part of the chord may start the configured command.
    key(keyboard, e.KEY_LEFTMETA, True)
    key(keyboard, e.KEY_Y, True)
    seat(lambda s: s["keys_down"] == 2)
    ordinary(events)
    first, last = (e.KEY_LEFTMETA, e.KEY_Y) if modifier_first else (e.KEY_Y, e.KEY_LEFTMETA)
    key(keyboard, first, False)
    seat(lambda s: s["keys_down"] == 1)
    ordinary(events)
    key(keyboard, last, False)
    desktop(None, focused=True)


@contextmanager
def grant(keyboard, events, *, modifier_first=False):
    trigger(keyboard, events, modifier_first=modifier_first)
    assert select([events], [], [], 5)[0]
    start_event = os.read(events, 4)
    assert len(start_event) == 4
    pid = int.from_bytes(start_event, sys.byteorder)
    child = os.pidfd_open(pid)
    try:
        process = Path("/proc") / str(pid)
        assert (process / "exe").samefile(INSTALLED / "assist-probe")
        assert f"PPid:\t{PID.read_text().strip()}" in (process / "status").read_text().splitlines()
        assert select([events], [], [], 5)[0] and os.read(events, 1) == b"+"
        ordinary(events)
        assert not select([child], [], [], 0)[0]
        yield
        # Revocation may reap the child before it can report socket EOF.
        assert select([child], [], [], 5)[0]
    finally:
        os.close(child)


def focused(name):
    if not framed(name):
        return False
    trace = (RUNTIME / f"{name}.trace").read_text()
    transitions = re.findall(r"wl_keyboard[@#]\d+\.(enter|leave)\(", trace)
    return transitions and transitions[-1] == "enter"


@contextmanager
def decoy():
    child = pilot()
    child["env"]["XDG_SESSION_TYPE"] = "wayland"
    with Popen(terminal(LOOKALIKE), stdin=DEVNULL, stdout=DEVNULL, stderr=DEVNULL, **child) as process:
        try:
            yield
        finally:
            process.terminate()
            process.wait(timeout=3)


def workflow(keyboard, events):
    frame = desktop(None, focused=True, ready=lambda: focused(TARGET))
    chord(keyboard, e.KEY_SPACE)
    desktop(frame, focused=True, ready=lambda: shown(1))
    _, target = shown(1)
    ordinary(events)

    # Placement IDs alone cannot prove which identity actually owns focus.
    with decoy():
        exercise(keyboard, events, target)


def exercise(keyboard, events, target):
    pair, other = wait_for(lambda: shown(2))
    assert pair == [target, other] and target != other
    desktop(None, focused=True, ready=lambda: focused(LOOKALIKE) and not focused(TARGET))
    trigger(keyboard, events)
    ordinary(events)
    assert shown(2) == (pair, other)

    def focus(direction, window):
        frame = desktop(None, focused=True)
        chord(keyboard, direction)
        name = TARGET if window == target else LOOKALIKE
        desktop(frame, focused=True, ready=lambda: shown(2) == (pair, window) and focused(name))
        ordinary(events)

    focus(e.KEY_LEFT, target)
    with grant(keyboard, events):
        assert shown(2) == (pair, target)
        key(keyboard, e.KEY_LEFTSHIFT, True)
        seat(lambda s: s["keys_down"] == 1)
    key(keyboard, e.KEY_LEFTSHIFT, False)
    desktop(None, focused=True)
    ordinary(events)

    with grant(keyboard, events, modifier_first=True):
        reload_profile(".removed")
    ordinary(events)
    trigger(keyboard, events)
    ordinary(events)
    reload_profile(".restored")
    # Normal focus navigation still works. Restoring the rule and returning
    # to its target cannot revive an old grant without another physical chord.
    focus(e.KEY_RIGHT, other)
    focus(e.KEY_LEFT, target)

    with grant(keyboard, events):
        # Ask for cover without pressing another key that could itself revoke.
        before = inventory()
        receipt = json.loads(check_output(["yam", "lock"], timeout=7, **pilot()))
        assert receipt == {"version": 1, "id": 1, "type": "locked", "epoch": before["epoch"]}
    wait_for(lambda: locked(before))
    assert not select([events], [], [], 0)[0]


def failure(kind, error, tb):
    for frame, line in traceback.walk_tb(tb):
        print(frame.f_code.co_name, line, file=sys.stderr)


if __name__ == "__main__":
    sys.excepthook = failure
    require_guest()
    if len(sys.argv) == 3 and sys.argv[1] == "--login":
        login(sys.argv[2])
    elif len(sys.argv) == 1 and os.getuid() == os.geteuid() == 0:
        with redirect_stdout(None), devices(keys=KEYS) as (keyboard, _), open_pad():
            # Observe launches from before the tty login gate is released.
            run(["mkfifo", "-m", "600", EVENTS], check=True, timeout=3, **pilot())
            events = os.open(EVENTS, os.O_RDWR | os.O_NONBLOCK | os.O_NOFOLLOW)
            try:
                start(export=False)
                check_environment()
                workflow(keyboard, events)
            finally:
                os.close(events)
                EVENTS.unlink()
        print("assist: private v1 bindings, exact focus, physical takeover, withdrawal and lock")
    else:
        raise SystemExit("invalid assist guest invocation")
