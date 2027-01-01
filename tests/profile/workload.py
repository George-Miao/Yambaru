"""The same application workload and confirmations on all private test desktops."""

from collections import defaultdict
from contextlib import ExitStack, contextmanager
import os
from pathlib import Path
import platform
from socket import socketpair
from time import monotonic, sleep

from apps import Browser, child, terminal
from crtc import Crtc
from desktops import configure, dispatch, inspect_desktop, session_env
from scanout import Scanout, cadence, summarize


def steps(rounds):
    # Visual order begins one, two, browser. After a swap, the neighboring
    # client must change. A compositor that merely keeps focus cannot pass.
    for _ in range(rounds):
        yield "swap-left", "browser", 1
        yield "focus-right", "two", 1
        yield "focus-left", "browser", 1
        yield "swap-right", "browser", 1
        yield "focus-left", "two", 1
        yield "focus-right", "browser", 1
        yield "fullscreen", "browser", 1
        yield "restore", "browser", 1
    yield "move-workspace", "browser", 2
    for _ in range(rounds):
        yield "workspace-up", "terminal", 1
        yield "workspace-down", "browser", 2


def wait_for(what, read, ready=bool, timeout=15):
    deadline = monotonic() + timeout
    while True:
        try:
            result = read()
            if ready(result):
                return result
        except BlockingIOError as error:
            result = str(error)
        if monotonic() >= deadline:
            raise TimeoutError(f"{what}: {result!r}")
        sleep(0.025)  # bounded polling of external state, never an action timer


def home(env, path):
    path.mkdir(mode=0o700)
    return dict(env, HOME=str(path), XDG_CACHE_HOME=str(path / "cache"),
                XDG_STATE_HOME=str(path / "state"), XDG_CONFIG_HOME=str(path / "config"),
                XDG_DATA_HOME=str(path / "data"))


@contextmanager
def desktop_session(params, root, runtime):
    name, refresh = params["name"], params["refresh_mhz"]
    width, height, scale = params["width"], params["height"], params["scale"]
    # Don't inherit an IPC endpoint, browser profile or parent display.
    keep = ("USER", "LOGNAME", "PATH", "XDG_DATA_DIRS", "XDG_SESSION_ID", "XKB_CONFIG_ROOT",
            "FONTCONFIG_FILE", "LANG", "SHELL", "LOCALE_ARCHIVE", "TZDIR")
    env = home({k: os.environ[k] for k in keep if k in os.environ}, root)
    if params["guest"]:
        env["LP_NUM_THREADS"] = "2"
    env.update(XDG_RUNTIME_DIR=str(runtime), LIBSEAT_BACKEND="logind", NO_AT_BRIDGE="1",
               GDK_BACKEND="wayland", MOZ_ENABLE_WAYLAND="1", GTK_USE_PORTAL="0")
    command, extra = configure(name, root, params["connector"], width, height, refresh, scale,
                               render_node=params["render_node"], guest=params["guest"])
    with ExitStack() as stack:
        channel = None
        fds = ()
        if name in ("yambaru", "vulkan"):
            channel, server = socketpair()
            stack.enter_context(channel)
            stack.enter_context(server)
            channel.settimeout(2)
            command += ["--profile-fd", str(server.fileno())]
            fds = (server.fileno(),)
        desktop = stack.enter_context(child(command, env | extra, root / "desktop.log", tty=True, pass_fds=fds))
        if channel is not None:
            server.close()

        def socket_name():
            if desktop.poll() is not None:
                raise RuntimeError(f"{name} exited {desktop.returncode}")
            sockets = [p for p in runtime.iterdir()
                       if p.name.startswith(("wayland-", "yambaru-")) and p.is_socket()]
            if sockets:
                endpoint, = sockets
                return endpoint.name

        display = wait_for("compositor socket", socket_name)
        env["WAYLAND_DISPLAY"] = display
        control = wait_for("private IPC", lambda: session_env(name, env))

        def inspect():
            return inspect_desktop(name, control)

        initial = wait_for("active workspace", inspect)
        expected_path = {"yambaru": ("pixman", "virtio_gpu"), "vulkan": ("vulkan", "vkms")}
        if not params["guest"] and name == "yambaru" and initial["backend"] != "vulkan":
            raise RuntimeError(f"expected native Vulkan: {initial}")
        if params["guest"] and name in expected_path and (initial["backend"], initial["driver"]) != expected_path[name]:
            raise RuntimeError(f"wrong guest rendering path: {initial}")
        if initial["workspace"] != 1 or initial["windows"]:
            raise ValueError(f"expected empty first desktop, got {initial}")
        actual = [initial[k] for k in ("connector", "width", "height", "refresh_mhz", "scale")]
        if actual[:4] != [params["connector"], width, height, refresh] or abs(actual[4] - scale) > .0001:
            raise ValueError(f"wrong output: {actual}")
        page = stack.enter_context(Browser())
        ids = {}
        for key in ("one", "two", "browser"):
            folder = root / key
            client = home(env, folder)
            # Separate terminal instances as well as homes. Tern can
            # otherwise reuse the first process, including its runtime.
            if key != "browser" and params["terminal"] == "tern":
                private = folder / "runtime"
                private.mkdir(mode=0o700)
                client.update(XDG_RUNTIME_DIR=str(private), WAYLAND_DISPLAY=str(runtime / display))
            if key == "browser":
                cmd = page.launch(folder)
                stack.callback(page.shutdown)
            else:
                cmd = terminal(params["terminal"], folder)
            app = stack.enter_context(child(cmd, client, root / f"{key}.log"))
            try:
                if key == "browser":
                    page.size(False)
                else:
                    wait_for(f"{key} drew its terminal", (folder / "painted").is_file, timeout=25)
            except TimeoutError:
                print(key, "exit", app.poll(), "desktop", inspect())
                raise
            state = wait_for(f"{key} focused", inspect, lambda s:
                             len(s["windows"]) == len(ids) + 1 and s["focused"] is not None
                             and set(s["windows"]) == {*ids.values(), s["focused"]})
            ids[key] = state["focused"]
            print("[profile]", name, "mapped", key, ids[key], flush=True)

        def perform(action, target, space):
            dispatch(name, action, control, channel)
            owners = ("one", "two") if target == "terminal" else (target,)
            expected = {ids[key]: key for key in owners}
            state = wait_for(f"{action} -> {target} on {space}", inspect, lambda s:
                             s["workspace"] == space and s["focused"] in expected
                             and set(s["windows"]) == set(ids.values()), timeout=4)
            witness = dict(focused=expected[state["focused"]], workspace=space)
            if name == "yambaru" and not params["guest"]:
                witness["at_focus"] = dict(frame=state["presented_frame"], timing=state["timing"])
            if action in ("fullscreen", "restore"):
                active = action == "fullscreen"
                if state["fullscreen"] not in (None, active):
                    raise ValueError(f"wrong fullscreen state after {action}")
                witness["browser"] = page.size(active)
            return witness

        yield dict(pid=desktop.pid, output=initial, browser=page.size(False)), perform


def measure(params, ready, perform, *, settled=None):
    pid = ready["pid"]
    card = Path(params["card"])
    refresh = params["refresh_mhz"]
    if params["name"] == "vulkan":
        crc = Path("/sys/kernel/debug/dri") / card.name[4:] / "crtc-0/crc"
        sampler = Scanout(crc, refresh, pid)
    else:
        sampler = Crtc(card, params["connector_id"], refresh, pid)
    samples = []
    groups = defaultdict(list)
    with sampler:
        for action, target, space in steps(params["rounds"]):
            witness = {}

            def trigger():
                witness.update(perform(action, target, space))

            result = sampler.sample(action, trigger)
            if result["status"] != "ok":
                raise RuntimeError(result)
            if not witness:
                raise RuntimeError(f"missing confirmation for {action}")
            result.update(witness)
            if settled is not None:
                # Read after the sampler's quiet tail, never in its timed loop.
                # The history is a rolling window, not an action-local counter.
                head = settled()
                result["settled"] = dict(frame=head["presented_frame"], timing=head.get("timing"))
            if "unreliable_intervals" in result:
                suspect = set(result["unreliable_intervals"])
                result["raw_intervals_ms"] = result["intervals_ms"]
                valid = [t for i, t in enumerate(result["intervals_ms"]) if i not in suspect]
                result.update(intervals_ms=valid, **cadence(valid))
                if result["sample_gaps"]:
                    # A gap can hide an A -> B -> A transition even if both
                    # endpoints were sampled. Keep raw values, not medians.
                    result["observed_span_ms"] = result["duration_ms"]
                    result["duration_ms"] = None
                    result["observed_changes"] = result["changed_frames"]
                    result["changed_frames"] = None
                if not result["first_change_reliable"]:
                    result["first_change_ms"] = None
            print("[profile]", params["name"], action, "changes", result["changed_frames"],
                  "usable intervals", len(result["intervals_ms"]), flush=True)
            samples.append(result)
            groups[action].append(result)
    return dict(params, **ready, samples=samples, kernel=platform.release(),
                summary={key: summarize(values) for key, values in groups.items()})
