"""One bounded Framework trial. The caller owns VT activation and restoration."""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import signal
import subprocess as sp
import sys
from tempfile import TemporaryDirectory
from time import monotonic, sleep


PAD = "PIXA3854:00 093A:1343 Touchpad"
DISPLAY = "fw-test"
ACTIVE = Path("/sys/class/tty/tty0/active")
PANEL = """
import termios
import time
flags = termios.tcgetattr(0)
flags[3] &= ~termios.ECHO
termios.tcsetattr(0, termios.TCSANOW, flags)
print('Yambaru | Framework native display and touchpad profile check')
for tick in range(120):
    print(f'\\rChecking tap on / off / on ... {tick}', end='', flush=True)
    time.sleep(0.25)
"""


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def preflight():
    uid = os.getuid()
    require(not sys.argv[1:] and uid == os.geteuid() != 0, "requires an unprivileged runner")
    runtime = Path(os.environ["XDG_RUNTIME_DIR"])
    info = runtime.stat()
    require(runtime.is_absolute() and info.st_uid == uid and info.st_mode & 0o777 == 0o700,
            "requires a private user runtime")
    require(os.ttyname(0) == "/dev/tty8" and ACTIVE.read_text().strip() == "tty8",
            "not on active tty8")
    session = sp.check_output(
        ["loginctl", "show-session", "self"], stdin=sp.DEVNULL, stderr=sp.DEVNULL,
        text=True, timeout=2,
    )
    require({f"User={uid}", "TTY=tty8", "Seat=seat0", "VTNr=8", "Active=yes", "Remote=no"}
            .issubset(session.splitlines()), "wrong local session")
    require(Path("/sys/class/dmi/id/sys_vendor").read_text().strip() == "Framework",
            "not a Framework")
    drm = Path("/sys/class/drm")
    cards = [p for p in drm.glob("card*") if p.name[4:].isdigit()]
    require(len(cards) == 1 and (cards[0] / "device/driver").resolve(strict=True).name == "xe",
            "expected one Intel xe card")
    connected = [p.parent.name for p in drm.glob("card*-*/status")
                 if p.read_text().strip() == "connected"]
    require(connected == [cards[0].name + "-eDP-1"], "expected only the internal eDP-1 panel")
    return runtime


def configure(run, tap):
    stage = run / "profile.new"
    stage.write_text(f'''version = 1
[touchpad]
tap = {str(tap).lower()}
drag = true
speed = 0.1
[outputs."eDP-1"]
mode = "sdr"
''')
    stage.replace(run / "profile.toml")


def observe(state, tap, previous=None):
    """Return a confirmed sample, or None while awaiting enumeration, focus or a flip."""
    require(state["active"], "seat inactive")
    if not previous and (not state["outputs"] or not state["pads"]):
        return None
    require(len(state["outputs"]) == len(state["pads"]) == 1, "unexpected display or pad count")
    head, = state["outputs"]
    pad, = state["pads"]
    require(head["driver"] == "xe" and head["connector"] == "eDP-1", "unexpected output")
    require(pad["name"] == PAD and pad["native_drag"] and pad["drag_requested"]
            and pad["resolution_source"] == "device" and pad["resolution_x"] == 24
            and pad["acceleration"] == "yambaru" and pad["speed"] == 0.1
            and pad["fallback_reason"] is None, "unexpected pad or ineffective native drag profile")
    focus = state["seat"]["focus"]
    if previous:
        old, = previous["outputs"]
        require(head["generation"] == old["generation"] and pad["id"] == previous["pads"][0]["id"],
                "panel or pad was replaced")
        if previous["seat"]["focus"] is not None:
            require(focus == previous["seat"]["focus"], "lost client focus")
    else:
        require(focus is None, "unexpected client before foot")
    frame = head["presented_frame"]
    if frame is None:
        return None
    color = head["signal"]
    require(color["requested"] == color["target"] == color["presented"] == "sdr"
            and color["format"] == "XR24", "missing confirmed SDR XR24 scanout")
    if previous and (focus is None or frame <= old["presented_frame"]):
        return None
    if pad["tap_requested"] is tap and pad["tap"] is tap:
        return state
    return None


@contextmanager
def child(command, run, env, stdin=sp.DEVNULL):
    require(not cancelled and ACTIVE.read_text().strip() == "tty8", "trial interrupted")
    process = sp.Popen(command, cwd=run, env=env, stdin=stdin, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
    try:
        yield process
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=1)
            except sp.TimeoutExpired:
                process.kill()
                process.wait(timeout=1)


def trial(run):
    env = dict(PATH=os.environ["PATH"], HOME=str(run), XDG_RUNTIME_DIR=str(run),
               XDG_DATA_DIRS="/run/opengl-driver/share:/run/current-system/sw/share",
               LANG="en_US.UTF-8", LIBSEAT_BACKEND="logind")
    configure(run, True)
    server = ["yambaru", "--native", "--drm-driver", "xe", "--socket", DISPLAY,
              "--config", run / "profile.toml"]
    client = ["foot", "--config=/dev/null", "-f", "monospace:size=19", "-W", "96x30",
              "-T", "Yambaru Framework", sys.executable, "-I", "-B", "-c", PANEL]
    deadline = monotonic() + 25
    panel = None

    def sample(label, tap, previous=None):
        end = min(deadline, monotonic() + (6 if previous else 10))
        while monotonic() < end:
            require(not cancelled and ACTIVE.read_text().strip() == "tty8", "trial interrupted")
            require(daemon.poll() is None, f"native daemon exited: {daemon.returncode}")
            require(panel is None or panel.poll() is None, "foot exited")
            if (run / DISPLAY).is_socket() and (run / "yambaru.sock").is_socket():
                reply = sp.check_output(["yam", "snapshot"], cwd=run, env=env,
                                        stdin=sp.DEVNULL, stderr=sp.DEVNULL, timeout=2)
                state = observe(json.loads(reply)["native"], tap, previous)
                require(not cancelled, "trial interrupted")
                if state:
                    return state
            sleep(0.06)
        raise RuntimeError(f"{label}: no fresh flip with the expected focus and tap profile")

    with child(server, run, env, stdin=None) as daemon:
        state = sample("initial", True)
        head = state["outputs"][0]
        frames = [head["presented_frame"]]
        with child(client, run, dict(env, WAYLAND_DISPLAY=DISPLAY)) as panel:
            for label, tap in (("focused", True), ("tap off", False), ("tap restored", True),
                               ("final", True)):
                if state["pads"][0]["tap"] != tap:
                    configure(run, tap)
                    daemon.send_signal(signal.SIGHUP)
                state = sample(label, tap, state)
                frames.append(state["outputs"][0]["presented_frame"])
            require(panel.poll() is None and daemon.poll() is None, "lost client or compositor")
    require(not cancelled, "trial interrupted")
    pad = state["pads"][0]
    print(f"PASS xe eDP-1 {head['width']}x{head['height']}@{head['refresh_mhz']/1000:g}Hz "
          f"SDR XR24 frames={frames}; foot focused; {pad['name']} {pad['resolution_x']} counts/mm "
          f"{pad['acceleration']} speed={pad['speed']}; native drag enabled; tap on/off/on. "
          "No physical gestures tested.")


cancelled = False


def cancel(signum, frame):
    # Let child creation and cleanup finish even when the runner cancels.
    global cancelled
    cancelled = True


if __name__ == "__main__":
    for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
        signal.signal(sig, cancel)
    os.umask(0o077)
    try:
        with TemporaryDirectory(dir=preflight(), prefix="fw-") as directory:
            require(not cancelled, "trial interrupted")
            trial(Path(directory))
    except (OSError, RuntimeError, ValueError, TypeError, KeyError, sp.SubprocessError) as exc:
        print(f"Framework smoke failed: {str(exc)[:300]}", file=sys.stderr)
        sys.exit(1)
