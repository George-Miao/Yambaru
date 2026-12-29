"""One bounded Linux trial. The caller owns VT activation and restoration."""

from contextlib import contextmanager
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import select
import signal
import stat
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


@dataclass(frozen=True)
class Gpu:
    drm: Path
    render: Path
    render_dev: int
    primary: tuple[int, int]
    device: tuple[int, int]

    def check(self, connector):
        # A hotplug can even reuse both DRM minors on a different device.
        require(discover(self.drm, self.render) == (connector, self), "connected DRM device changed")


def discover(drm, render=None):
    connected = [p.parent.name for p in drm.glob("card*-*/status")
                 if p.read_text().strip() == "connected"]
    require(len(connected) == 1, "requires exactly one connected physical display")
    card, connector = connected[0].split("-", 1)
    require(re.fullmatch(r"card[0-9]+", card) and re.fullmatch(r"[A-Za-z0-9-]+", connector)
            and not connector.startswith(("Virtual-", "Writeback-", "Unknown-")),
            "unsupported connector")
    gpu = None
    if render is not None:
        # Match the actual character device, not just a plausible basename.
        node = render.lstat()
        entry = drm / render.name
        require(stat.S_ISCHR(node.st_mode) and os.major(node.st_rdev) == 226
                and (entry / "dev").read_text().strip() == f"226:{os.minor(node.st_rdev)}",
                "wrong DRM render node")
        device = (drm / card / "device").stat()
        require(os.path.samestat(device, (entry / "device").stat()),
                "render node does not belong to the connected display")
        primary = (drm / card / "dev").read_text().strip()
        require(re.fullmatch(r"226:[0-9]+", primary), "invalid DRM primary")
        gpu = Gpu(drm, render, node.st_rdev, tuple(map(int, primary.split(":"))),
                  (device.st_dev, device.st_ino))
    # The bus binding (e.g. vc4-drm) is not DRM_IOCTL_VERSION.name (vc4).
    # Leave card probing to the seat owner and pin its reported driver.
    return connector, gpu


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


def trial_options(flags):
    if flags[:1] == ["--cadence"]:
        require(len(flags) >= 2, "missing cadence scale")
        units = int(flags[1])
        require(120 <= units <= 360, "invalid cadence scale")
        options = flags[2:]
        render = None
        if options[:1] == ["--dmabuf"]:
            require(len(options) == 2 and re.fullmatch(r"/dev/dri/renderD[0-9]+", options[1]),
                    "invalid DRM render node")
            render = Path(options[1])
        else:
            require(options in ([], ["--vkms"]), "unexpected cadence argument")
        return False, "--vkms" in options, True, units / 120, render
    allowed = ("--desktop", "--require-pad", "--vkms")
    require(flags == [flag for flag in allowed if flag in flags], "unexpected argument")
    return "--require-pad" in flags, "--vkms" in flags, "--desktop" in flags, None, None


def preflight():
    uid = os.getuid()
    require_pad, vkms, desktop, scale, render = trial_options(sys.argv[1:])
    require(uid == os.geteuid() != 0, "requires an unprivileged runner")
    runtime = Path(os.environ["XDG_RUNTIME_DIR"])
    info = runtime.stat()
    require(runtime.is_absolute() and info.st_uid == uid and info.st_mode & 0o777 == 0o700,
            "requires a private user runtime")
    tty = active_tty()
    with child(["loginctl", "show-session", "self"], None, None, stdout=sp.PIPE) as login:
        session = capture(login, monotonic() + 2, 65536).decode()
    require({f"User={uid}", f"TTY={tty}", f"VTNr={tty[3:]}", "Active=yes", "Remote=no"}
            .issubset(session.splitlines()), "wrong local session")
    if vkms:
        connector, gpu = discover_vkms(Path("/sys/bus/faux/devices/vkms/drm")), None
    else:
        connector, gpu = discover(Path("/sys/class/drm"), render)
    return runtime, connector, require_pad, vkms, desktop, scale, gpu


def configure(run, connector, tap, desktop, scale=None):
    if scale is not None:
        (run / "profile.toml").write_text(f'''version = 1
[keyboard]
bindings = []
[desktop]
show_fps = true
[outputs."{connector}"]
mode = "sdr"
scale = {scale}
''')
        return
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


def has_interval(head):
    return (head.get("fps") or 0) > 0 and (head.get("last_frame_us") or 0) > 0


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
    # Cadence does not configure or qualify input devices.
    pads = state["pads"] if tap is not None else []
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
        if tap is not None and (previous["pads"] or previous["seat"]["focus"] is not None):
            require(sorted(p["id"] for p in pads) == sorted(p["id"] for p in previous["pads"]),
                    "touchpad set changed")
        if previous["seat"]["focus"] is not None:
            require(focus == previous["seat"]["focus"], "lost client focus")
    else:
        require(focus is None, "unexpected initial client")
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
    # The first flip after an idle gap starts a new history, not an interval.
    if tap is None and previous and not has_interval(head):
        pending.append("waiting for flip timing")
    if any(p["tap_requested"] is not tap for p in pads):
        pending.append("requested tap setting not applied")
    elif any(p["tap"] is not tap for p in pads):
        pending.append("effective tap setting not yet applied")
    if desktop and tap is not None and state["keyboard"]["repeat_rate_hz"] != REPEAT_RATE[tap]:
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
        require(not placements, "unexpected initial desktop client")
        return Receipt(epoch, revision, output, workspace, None)

    # The stream advances on inventory changes, not on every page flip.
    # Mapping a client must advance it; an unchanged owner across reloads need not.
    require(len(placements) <= 1, "expected only one desktop client")
    if not placements or not all(placements[0][k] for k in ("displayed", "controller", "focused")):
        require(previous.window is None, "lost displayed client focus")
        return None
    owner, = placements
    window = identity(owner["window"])
    require(owner["home"] and state["keyboard"] == head["key"], "wrong desktop keyboard owner")
    if previous.window is None:
        require(revision > previous.revision, "stale client presentation")
    else:
        require(window == previous.window, "displayed client was replaced")
    return Receipt(epoch, revision, output, workspace, window)


def require_primary(head, primary):
    reported = head.get("drm_primary")
    require(isinstance(reported, list) and all(type(n) is int for n in reported)
            and tuple(reported) == primary, "missing or mismatched DRM primary")


def cadence_report(data, initial, head, scale, primary=None):
    def unique_fields(pairs):
        fields = dict(pairs)
        require(len(fields) == len(pairs), "duplicate cadence field")
        return fields
    for key in ("width", "height", "refresh_mhz", "backend", "scale"):
        require(initial[key] == head[key], f"changed {key}")
    require(head["scale"] == scale, "wrong output scale")
    require(head["backend"] in ("vulkan", "pixman"), "unknown composition backend")
    require(has_interval(head), "missing flip timing")
    report = json.loads(data, object_pairs_hook=unique_fields)
    require(isinstance(report, dict) and report.keys() == {"transport", "source", "small", "full"},
            "missing or unexpected cadence fields")
    transport = "shm" if primary is None else "dmabuf"
    require(report["transport"] == transport, "wrong cadence transport")
    if primary is not None:
        require_primary(initial, primary)
        require_primary(head, primary)
        require(head["backend"] == "vulkan" and head["driver"] != "vkms",
                "DMA-BUF cadence requires a physical Vulkan output")
    source = "wp_presentation" if head["backend"] == "vulkan" else "wl_callback"
    require(report["source"] == source, "wrong timing source for backend")
    lines = [
        f"{head['driver']} {head['connector']} {head['width']}x{head['height']}@"
        f"{head['refresh_mhz']/1000:.3f}Hz SDR XR24 scale={scale} backend={head['backend']} source={source} "
        f"transport={transport} frames={initial['presented_frame']}->{head['presented_frame']} "
        f"fps={head['fps']} last_frame_us={head['last_frame_us']}"
    ]
    fields = ("samples", "elapsed_us", "median_us", "p99_us", "missed", "refresh_ns")
    for case in ("small", "full"):
        stats = report[case]
        require(isinstance(stats, dict) and stats.keys() == set(fields)
                and all(type(value) is int for value in stats.values()), f"invalid {case} fields")
        samples, elapsed, median, p99, missed, refresh = (stats[k] for k in fields)
        require(samples >= 16 and 0 <= missed <= samples and 0 < median <= p99 <= elapsed
                and refresh == 1_000_000_000_000 // head["refresh_mhz"], f"invalid {case} timing")
        lines.append(f"{case}: fps={samples * 1_000_000 / elapsed:.3f} "
                     + " ".join(f"{key}={stats[key]}" for key in fields))
    if head["driver"] == "vkms":
        lines.append("Virtual display only; no physical scanout tested.")
    lines.append("PASS cadence: small and full presented.")
    return "\n".join(lines)


@contextmanager
def child(command, run, env, stdin=sp.DEVNULL, stdout=sp.DEVNULL, stderr=sp.DEVNULL, *, graceful=False):
    require(not cancelled, "trial interrupted")
    active_tty()
    process = sp.Popen(command, cwd=run, env=env, stdin=stdin, stdout=stdout, stderr=stderr)
    try:
        yield process
    finally:
        if process.stdin:
            process.stdin.close()
        if process.stdout:
            process.stdout.close()
        if process.poll() is None and (graceful or not cancelled):
            process.terminate()
            try:
                process.wait(timeout=1)
            except sp.TimeoutExpired:
                pass
        if process.poll() is None:
            process.kill()
            process.wait(timeout=1)


def capture(process, end, limit, *, line=False):
    """Read a bounded reply, checking cancellation even after a child closes stdout."""
    data = bytearray()
    eof = False
    while True:
        require(not cancelled, "trial interrupted")
        remaining = end - monotonic()
        require(remaining > 0, f"{process.args[0]} timed out")
        wait = min(0.05, remaining)
        if eof:
            try:
                status = process.wait(timeout=wait)
            except sp.TimeoutExpired:
                continue
            if status:
                raise RuntimeError(f"{process.args[0]} exited {status}: {data[:240].decode(errors='replace')}")
            require(not line, "cadence client exited before acknowledgement")
            return data
        if not select.select([process.stdout], [], [], wait)[0]:
            continue
        chunk = os.read(process.stdout.fileno(), min(65536, limit + 1 - len(data)))
        if not chunk:
            eof = True
            continue
        data.extend(chunk)
        require(len(data) <= limit, f"excessive {process.args[0]} output")
        if line and b"\n" in chunk:
            require(data.find(b"\n") == len(data) - 1, "unexpected trailing cadence output")
            return data


def refresh_interval(panel, end):
    # Only recover an expired counter, never restart a measured workload.
    require(not cancelled, "trial interrupted")
    os.write(panel.stdin.fileno(), b"R")
    require(capture(panel, end, 2, line=True) == b"R\n", "missing interval refresh")


def acknowledge(panel, end):
    require(not cancelled, "trial interrupted")
    os.write(panel.stdin.fileno(), b"1")
    panel.stdin.close()
    capture(panel, end, 0)


def trial(run, connector, require_pad, vkms, desktop, scale, gpu):
    env = dict(PATH=os.environ["PATH"], HOME=str(run), XDG_RUNTIME_DIR=str(run),
               LANG="C.UTF-8", LIBSEAT_BACKEND="logind")
    for key in ("XDG_DATA_DIRS", "XKB_CONFIG_ROOT", "FONTCONFIG_FILE"):
        if key in os.environ:
            env[key] = os.environ[key]
    tap = True if scale is None else None
    configure(run, connector, tap, desktop, scale)
    server = ["yambaru", "--native"]
    if desktop:
        server.append("--desktop")
    server.extend(("--socket", DISPLAY, "--config", run / "profile.toml"))
    if vkms:
        server.extend(("--drm-driver", "vkms"))
    deadline = monotonic() + 25
    panel = None
    receipt = None

    def query(command, end):
        with child(["yam", command], run, env, stdout=sp.PIPE) as yam:
            reply = capture(yam, min(end, monotonic() + 2), 1 << 20)
        require(not cancelled, "trial interrupted")
        return json.loads(reply)

    def sample(label, tap, previous=None):
        nonlocal receipt
        end = min(deadline, monotonic() + (6 if previous else 10))
        reason = "no native snapshot"
        refreshed = False
        while monotonic() < end:
            require(not cancelled, "trial interrupted")
            active_tty()
            require(daemon.poll() is None, f"native daemon exited: {daemon.returncode}")
            if panel is not None and panel.poll() is not None:
                raise RuntimeError(f"client exited {panel.returncode} before snapshot")
            if (run / DISPLAY).is_socket() and (run / "yambaru.sock").is_socket():
                snapshot = query("snapshot", end)
                native = snapshot["native"]
                reason = wait_reason(native, connector, tap, previous, require_pad, vkms, desktop)
                # The live counter expires after one second. A long last
                # interval or slow snapshot must not strand an idle client.
                if previous and tap is None and not has_interval(native["outputs"][0]):
                    require(not refreshed, "no flip interval after receipt refresh")
                    refresh_interval(panel, end)
                    refreshed = True
                    continue
                if reason is None and desktop:
                    current = desktop_receipt(snapshot, query("desktop", end), receipt)
                    if current is None:
                        reason = "waiting for displayed client focus" if receipt else "waiting for displayed workspace"
                    else:
                        receipt = current
                if reason is None:
                    return native
            sleep(0.06)
        raise RuntimeError(f"{label}: {reason}")

    # Even after a cancelled request, allow the compositor to drain submitted
    # work and disable the CRTC within the guardian's termination grace.
    with child(server, run, env, stdin=None, graceful=True) as daemon:
        state = sample("initial", tap)
        head = state["outputs"][0]
        if scale is not None:
            client = ["yambaru-native-clients", "--cadence", run / DISPLAY, "--wait-ack"]
            primary = None
            if gpu is not None:
                primary = gpu.primary
                require_primary(head, primary)
                gpu.check(connector)
                client.extend(("--dmabuf", gpu.render))
            end = min(deadline, monotonic() + 14)
            with child(client, run, env, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.STDOUT) as panel:
                # The report follows both workloads. The last buffer stays mapped
                # until we confirm its focused desktop and the output interval.
                data = capture(panel, end, 8192, line=True)
                if not data.startswith(b"{"):
                    raise RuntimeError(f"cadence client failed: {data[:240].decode(errors='replace')}")
                timed = sample("timed", tap, state)
                report = cadence_report(data, head, timed["outputs"][0], scale, primary)
                if gpu is not None:
                    gpu.check(connector)
                acknowledge(panel, deadline)
                active_tty()
                require(not cancelled and daemon.poll() is None, "cadence interrupted")
            print(report)
            return
        client = ["foot", "--config=/dev/null", "-f", "monospace:size=19", "-W", "96x30",
                  "-T", "Yambaru native smoke", sys.executable, "-I", "-B", "-c", PANEL]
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
        runtime, *options = preflight()
        with TemporaryDirectory(dir=runtime, prefix="smoke-") as directory:
            require(not cancelled, "trial interrupted")
            trial(Path(directory), *options)
    except (OSError, RuntimeError, ValueError, TypeError, KeyError, sp.SubprocessError) as exc:
        print(f"Native smoke failed: {str(exc)[:300]}", file=sys.stderr)
        sys.exit(1)
