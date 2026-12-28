"""One bounded Linux trial. The caller owns VT activation and restoration."""

from contextlib import contextmanager
from dataclasses import dataclass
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
# Toggle client repeat with tap so both reloads are observable even without a pad.
REPEAT_RATE = {True: 25, False: 0}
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
    allowed = ("--desktop", "--require-pad", "--vkms")
    require(flags == [flag for flag in allowed if flag in flags], "unexpected argument")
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
    return runtime, connector, "--require-pad" in flags, vkms, "--desktop" in flags


def configure(run, connector, tap, desktop):
    keyboard = ""
    if desktop:
        keyboard = f"[keyboard]\nbindings = []\nrepeat_rate_hz = {REPEAT_RATE[tap]}\n"
    stage = run / "profile.new"
    stage.write_text(f'''version = 1
[touchpad]
tap = {str(tap).lower()}
drag = true
speed = 0.1
[outputs."{connector}"]
mode = "sdr"
{keyboard}''')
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


def wait_reason(state, connector, tap, previous=None, require_pad=False, vkms=False, desktop=False):
    """Report pending gates, or None if ready. Broken invariants fail immediately."""
    if previous is None:
        reason = initial_wait(state, require_pad)
        if reason:
            return reason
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
    pending = []
    frame = head["presented_frame"]
    if frame is None or frame <= 0:
        pending.append("no confirmed flip")
    else:
        color = head["signal"]
        require(color["requested"] == color["target"] == color["presented"] == "sdr"
                and color["format"] == "XR24", "missing confirmed SDR XR24 scanout")
        if previous and frame <= old["presented_frame"]:
            pending.append("presented frame did not advance")
    if previous and focus is None:
        pending.append("waiting for client focus")
    if any(p["tap_requested"] is not tap for p in pads):
        pending.append("requested tap setting not applied")
    elif any(p["tap"] is not tap for p in pads):
        pending.append("effective tap setting not yet applied")
    if desktop and state["keyboard"]["repeat_rate_hz"] != REPEAT_RATE[tap]:
        pending.append("keyboard profile not yet applied")
    return "; ".join(pending) if pending else None


@dataclass(frozen=True)
class Receipt:
    epoch: int
    revision: int
    output: tuple
    workspace: tuple
    window: tuple | None


def identity(key):
    slot, generation = key["slot"], key["generation"]
    require(slot >= 0 and generation > 0, "invalid desktop identity")
    return slot, generation


def desktop_receipt(snapshot, event, previous=None):
    """Join confirmed views, never a policy placement or seat focus alone."""
    require(snapshot["type"] == "snapshot" and event["type"] == "desktop", "unexpected yam reply")
    epoch, revision = event["epoch"], event["revision"]
    require(epoch == snapshot["epoch"] and (not previous or epoch == previous.epoch),
            "desktop session changed")
    require(not previous or revision >= previous.revision, "stale desktop revision")
    native, = snapshot["native"]["outputs"]
    shown = native.get("workspace")
    state = event["state"]
    outputs = state["outputs"]
    if not outputs or shown is None:
        require(not previous, "lost displayed workspace")
        return None
    require(len(outputs) == 1, "expected one desktop output")
    head, = outputs
    require(head["connector"] == native["connector"], "wrong desktop connector")
    view = head["displayed"]
    if view is None:
        require(not previous, "lost desktop view")
        return None

    # KMS generations and desktop output keys are separate identities. Only
    # the workspace key and session epoch are shared by the two reports.
    output = identity(head["key"])
    workspace = identity(view["workspace"])
    require(workspace == identity(shown) and not view["overview"] and shown["mode"] == "idle"
            and shown["offset"] == shown["switches"] == 0, "wrong displayed workspace")
    require(not previous or (output == previous.output and workspace == previous.workspace),
            "desktop output or workspace changed")
    placements = None
    for space in head["workspaces"]:
        if space["key"] == view["workspace"]:
            require(placements is None, "duplicate displayed workspace")
            placements = space["placements"]
        else:
            require(not space["placements"], "unexpected placement on hidden workspace")
    require(placements is not None, "displayed workspace missing from desktop")
    if not previous:
        require(not placements, "unexpected desktop client before foot")
        return Receipt(epoch, revision, output, workspace, None)

    # The stream advances on inventory changes, not on every page flip.
    # Mapping foot must advance it; an unchanged owner across reloads need not.
    require(len(placements) <= 1, "expected only foot on the desktop")
    if not placements or not all(placements[0][k] for k in ("displayed", "controller", "focused")):
        require(previous.window is None, "lost displayed foot focus")
        return None
    owner, = placements
    window = identity(owner["window"])
    require(owner["home"] and state["keyboard"] == head["key"], "wrong desktop keyboard owner")
    if previous.window is None:
        require(revision > previous.revision, "stale foot presentation")
    else:
        require(window == previous.window, "displayed foot was replaced")
    return Receipt(epoch, revision, output, workspace, window)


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


def trial(run, connector, require_pad, vkms, desktop):
    env = dict(PATH=os.environ["PATH"], HOME=str(run), XDG_RUNTIME_DIR=str(run),
               LANG="C.UTF-8", LIBSEAT_BACKEND="logind")
    for key in ("XDG_DATA_DIRS", "XKB_CONFIG_ROOT", "FONTCONFIG_FILE"):
        if key in os.environ:
            env[key] = os.environ[key]
    configure(run, connector, True, desktop)
    server = ["yambaru", "--native"]
    if desktop:
        server.append("--desktop")
    server.extend(("--socket", DISPLAY, "--config", run / "profile.toml"))
    if vkms:
        server.extend(("--drm-driver", "vkms"))
    client = ["foot", "--config=/dev/null", "-f", "monospace:size=19", "-W", "96x30",
              "-T", "Yambaru native smoke", sys.executable, "-I", "-B", "-c", PANEL]
    deadline = monotonic() + 25
    panel = None
    receipt = None

    def query(command, end):
        reply = sp.check_output(["yam", command], cwd=run, env=env, stdin=sp.DEVNULL,
                                stderr=sp.DEVNULL, timeout=min(2, max(0, end - monotonic())))
        require(not cancelled, "trial interrupted")
        return json.loads(reply)

    def sample(label, tap, previous=None):
        nonlocal receipt
        end = min(deadline, monotonic() + (6 if previous else 10))
        reason = "no native snapshot"
        while monotonic() < end:
            require(not cancelled, "trial interrupted")
            active_tty()
            require(daemon.poll() is None, f"native daemon exited: {daemon.returncode}")
            require(panel is None or panel.poll() is None, "foot exited")
            if (run / DISPLAY).is_socket() and (run / "yambaru.sock").is_socket():
                snapshot = query("snapshot", end)
                native = snapshot["native"]
                reason = wait_reason(native, connector, tap, previous, require_pad, vkms, desktop)
                if reason is None and desktop:
                    current = desktop_receipt(snapshot, query("desktop", end), receipt)
                    if current is None:
                        reason = "waiting for displayed foot focus" if receipt else "waiting for displayed workspace"
                    else:
                        receipt = current
                if reason is None:
                    return native
            sleep(0.06)
        raise RuntimeError(f"{label}: {reason}")

    with child(server, run, env, stdin=None) as daemon:
        state = sample("initial", True)
        head = state["outputs"][0]
        frames = [head["presented_frame"]]
        with child(client, run, dict(env, WAYLAND_DISPLAY=DISPLAY)) as panel:
            state = sample("focused", True, state)
            frames.append(state["outputs"][0]["presented_frame"])
            if state["pads"] or desktop:
                for label, tap in (("tap off", False), ("tap restored", True)):
                    configure(run, connector, tap, desktop)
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
    if desktop:
        print("PASS desktop: workspace and focused foot presented across reloads.")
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
        runtime, connector, require_pad, vkms, desktop = preflight()
        with TemporaryDirectory(dir=runtime, prefix="smoke-") as directory:
            require(not cancelled, "trial interrupted")
            trial(Path(directory), connector, require_pad, vkms, desktop)
    except (OSError, RuntimeError, ValueError, TypeError, KeyError, sp.SubprocessError) as exc:
        print(f"Native smoke failed: {str(exc)[:300]}", file=sys.stderr)
        sys.exit(1)
