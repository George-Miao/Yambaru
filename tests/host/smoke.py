"""One bounded Linux trial. The caller owns VT activation and restoration."""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import signal
import subprocess as sp
import sys
from tempfile import TemporaryDirectory
from time import monotonic, sleep


DISPLAY = "native-smoke"
ACTIVE = Path("/sys/class/tty/tty0/active")
PANEL = """
import termios
import time
flags = termios.tcgetattr(0)
flags[3] &= ~termios.ECHO
termios.tcsetattr(0, termios.TCSANOW, flags)
print('Yambaru | Native scanout and input check')
for tick in range(120):
    print(f'\\rChecking native presentation ... {tick}', end='', flush=True)
    time.sleep(0.25)
"""


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def discover(drm):
    connected = [p.parent.name for p in drm.glob("card*-*/status")
                 if p.read_text().strip() == "connected"]
    require(len(connected) == 1, "requires exactly one connected physical display")
    card, connector = connected[0].split("-", 1)
    require(re.fullmatch(r"card[0-9]+", card) and re.fullmatch(r"[A-Za-z0-9-]+", connector)
            and not connector.startswith(("Virtual-", "Writeback-", "Unknown-")),
            "unsupported connector")
    # The bus binding (e.g. vc4-drm) is not DRM_IOCTL_VERSION.name (vc4).
    # Leave card probing to the seat owner and pin its reported driver.
    return connector


def discover_vkms(drm):
    # The kernel exposes VKMS separately from the guest's emulated display.
    connected = [status.parent.name for status in drm.glob("card[0-9]*/card*-*/status")
                 if status.read_text().strip() == "connected"]
    require(len(connected) == 1, "requires exactly one connected VKMS display")
    match = re.fullmatch(r"card[0-9]+-(Virtual-[0-9]+)", connected[0])
    require(match, "unsupported VKMS connector")
    return match[1]


def active_tty():
    tty = os.ttyname(0)
    require(re.fullmatch(r"/dev/tty[1-9][0-9]*", tty)
            and ACTIVE.read_text().strip() == Path(tty).name, "requires an active Linux VT")
    return Path(tty).name


def preflight():
    uid = os.getuid()
    flags = sys.argv[1:]
    require(flags in ([], ["--require-pad"], ["--vkms"], ["--require-pad", "--vkms"]),
            "unexpected argument")
    require(uid == os.geteuid() != 0, "requires an unprivileged runner")
    runtime = Path(os.environ["XDG_RUNTIME_DIR"])
    info = runtime.stat()
    require(runtime.is_absolute() and info.st_uid == uid and info.st_mode & 0o777 == 0o700,
            "requires a private user runtime")
    tty = active_tty()
    session = sp.check_output(
        ["loginctl", "show-session", "self"], stdin=sp.DEVNULL, stderr=sp.DEVNULL,
        text=True, timeout=2,
    )
    require({f"User={uid}", f"TTY={tty}", f"VTNr={tty[3:]}", "Active=yes", "Remote=no"}
            .issubset(session.splitlines()), "wrong local session")
    vkms = "--vkms" in flags
    connector = (discover_vkms(Path("/sys/bus/faux/devices/vkms/drm")) if vkms
                 else discover(Path("/sys/class/drm")))
    return runtime, connector, "--require-pad" in flags, vkms


def configure(run, connector, tap):
    stage = run / "profile.new"
    stage.write_text(f'''version = 1
[touchpad]
tap = {str(tap).lower()}
drag = true
speed = 0.1
[outputs."{connector}"]
mode = "sdr"
''')
    stage.replace(run / "profile.toml")


def initial_wait(state, require_pad):
    """IPC can come up before seat activation, the first flip and input enumeration."""
    if not state["active"]:
        return "seat inactive"
    if not state["outputs"]:
        return "no output detected"
    if not state["outputs"][0]["presented_frame"]:
        return "no confirmed flip"
    if require_pad and not state["pads"]:
        return "required touchpad not detected"
    return None


def observe(state, connector, tap, previous=None, require_pad=False, vkms=False):
    """Wait only for enumeration, client focus, a confirmed flip or a deferred reload."""
    if previous is None and initial_wait(state, require_pad):
        return None
    require(state["active"], "seat inactive")
    require(len(state["outputs"]) == 1, "expected one output")
    head, = state["outputs"]
    require(head["driver"] and (head["driver"] == "vkms") == vkms
            and head["connector"] == connector, "unexpected output")
    require(all(head[k] > 0 for k in ("width", "height", "refresh_mhz")), "invalid mode")
    pads = state["pads"]
    for pad in pads:
        require(pad["native_drag"] and pad["drag_requested"] and pad["resolution_source"] == "device"
                and (pad["resolution_x"] or 0) > 0 and pad["acceleration"] == "yambaru"
                and pad["speed"] == 0.1 and pad["fallback_reason"] is None,
                "unsupported native touchpad calibration or drag")
    focus = state["seat"]["focus"]
    if previous:
        old, = previous["outputs"]
        require(head["driver"] == old["driver"] and head["generation"] == old["generation"],
                "display was replaced")
        # An optional pad may first appear between the initial flip and client focus.
        if previous["pads"] or previous["seat"]["focus"] is not None:
            require(sorted(p["id"] for p in pads) == sorted(p["id"] for p in previous["pads"]),
                    "touchpad set changed")
        if previous["seat"]["focus"] is not None:
            require(focus == previous["seat"]["focus"], "lost client focus")
    else:
        require(focus is None, "unexpected client before foot")
    frame = head["presented_frame"]
    if frame is None or frame <= 0:
        return None
    color = head["signal"]
    require(color["requested"] == color["target"] == color["presented"] == "sdr"
            and color["format"] == "XR24", "missing confirmed SDR XR24 scanout")
    if previous and (focus is None or frame <= old["presented_frame"]):
        return None
    if all(p["tap_requested"] is tap and p["tap"] is tap for p in pads):
        return state
    return None


@contextmanager
def child(command, run, env, stdin=sp.DEVNULL):
    require(not cancelled, "trial interrupted")
    active_tty()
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


def trial(run, connector, require_pad, vkms):
    env = dict(PATH=os.environ["PATH"], HOME=str(run), XDG_RUNTIME_DIR=str(run),
               LANG="C.UTF-8", LIBSEAT_BACKEND="logind")
    for key in ("XDG_DATA_DIRS", "XKB_CONFIG_ROOT", "FONTCONFIG_FILE"):
        if key in os.environ:
            env[key] = os.environ[key]
    configure(run, connector, True)
    server = ["yambaru", "--native", "--socket", DISPLAY,
              "--config", run / "profile.toml"]
    if vkms:
        server.extend(("--drm-driver", "vkms"))
    client = ["foot", "--config=/dev/null", "-f", "monospace:size=19", "-W", "96x30",
              "-T", "Yambaru native smoke", sys.executable, "-I", "-B", "-c", PANEL]
    deadline = monotonic() + 25
    panel = None

    def sample(label, tap, previous=None):
        end = min(deadline, monotonic() + (6 if previous else 10))
        snapshot = None
        while monotonic() < end:
            require(not cancelled, "trial interrupted")
            active_tty()
            require(daemon.poll() is None, f"native daemon exited: {daemon.returncode}")
            require(panel is None or panel.poll() is None, "foot exited")
            if (run / DISPLAY).is_socket() and (run / "yambaru.sock").is_socket():
                reply = sp.check_output(["yam", "snapshot"], cwd=run, env=env,
                                        stdin=sp.DEVNULL, stderr=sp.DEVNULL, timeout=2)
                snapshot = json.loads(reply)["native"]
                state = observe(snapshot, connector, tap, previous, require_pad, vkms)
                require(not cancelled, "trial interrupted")
                if state:
                    return state
            sleep(0.06)
        if snapshot is None:
            raise RuntimeError(f"{label}: no native snapshot")
        if previous is None:
            raise RuntimeError(f"initial: {initial_wait(snapshot, require_pad) or 'tap profile not applied'}")
        raise RuntimeError(f"{label}: no fresh flip with the expected focus and tap profile")

    with child(server, run, env, stdin=None) as daemon:
        state = sample("initial", True)
        head = state["outputs"][0]
        frames = [head["presented_frame"]]
        with child(client, run, dict(env, WAYLAND_DISPLAY=DISPLAY)) as panel:
            state = sample("focused", True, state)
            frames.append(state["outputs"][0]["presented_frame"])
            if state["pads"]:
                for label, tap in (("tap off", False), ("tap restored", True)):
                    configure(run, connector, tap)
                    daemon.send_signal(signal.SIGHUP)
                    state = sample(label, tap, state)
                    frames.append(state["outputs"][0]["presented_frame"])
            state = sample("final", True, state)
            frames.append(state["outputs"][0]["presented_frame"])
            require(panel.poll() is None and daemon.poll() is None, "lost client or compositor")
    require(not cancelled, "trial interrupted")
    print(f"PASS {head['driver']} {connector} {head['width']}x{head['height']}@{head['refresh_mhz']/1000:g}Hz "
          f"SDR XR24 frames={frames}; foot focused.")
    if vkms:
        print("Virtual display only; no physical scanout tested.")
    if not state["pads"]:
        print("SKIP touchpad profile: no touchpad detected.")
    for pad in state["pads"]:
        print(f"PASS pad {pad['id']} {pad['resolution_x']} counts/mm {pad['acceleration']} "
              f"speed={pad['speed']}; native drag enabled; tap on/off/on.")
    print("No physical gestures tested.")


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
        runtime, connector, require_pad, vkms = preflight()
        with TemporaryDirectory(dir=runtime, prefix="smoke-") as directory:
            require(not cancelled, "trial interrupted")
            trial(Path(directory), connector, require_pad, vkms)
    except (OSError, RuntimeError, ValueError, TypeError, KeyError, sp.SubprocessError) as exc:
        print(f"Native smoke failed: {str(exc)[:300]}", file=sys.stderr)
        sys.exit(1)
