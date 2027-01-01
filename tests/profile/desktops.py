"""Native compositor profiles and commands for private single-output sessions."""

import json
from pathlib import Path
import re
from subprocess import check_output


def configure(
    name: str, root: Path, connector: str, width: int, height: int, refresh_mhz: int,
    scale: float, *, render_node: str, guest: bool,
) -> tuple[list[str], dict[str, str]]:
    """Write a private profile. Start the returned argv without a parent display."""
    if not re.fullmatch(r"[A-Za-z0-9_.-]+", connector):
        raise ValueError("expected a DRM connector name")
    if not re.fullmatch(r"/dev/dri/renderD[0-9]+", render_node):
        raise ValueError("expected a DRM render node")

    if name in ("yambaru", "vulkan"):
        path = root / "yambaru.toml"
        driver = ["--drm-driver", "virtio_gpu"] if guest else []
        extra = {}
        if name == "vulkan":
            # A distinct VKMS control, not part of the virtio comparison.
            driver = ["--drm-driver", "vkms"]
            icd = Path("/etc/motion-guest").read_text().strip()
            extra = dict(YAMBARU_RENDER_KVM="1", YAMBARU_RENDER_VKMS="1",
                         VK_DRIVER_FILES=icd, YAMBARU_LAVAPIPE=icd)
        path.write_text(f'''version = 1

[outputs."{connector}"]
scale = {scale}
timing = {{ width = {width}, height = {height}, refresh_mhz = {refresh_mhz} }}

[scene.window]

[keyboard]
extra_bindings = [
    {{ code = 105, modifiers = ["super", "shift"], action = "move-column-left" }},
    {{ code = 106, modifiers = ["super", "shift"], action = "move-column-right" }},
    {{ code = 108, modifiers = ["super", "shift"], action = "move-to-next-workspace" }},
]
''')
        return ["yambaru", "--native", "--desktop", *driver,
                "--socket", "yambaru-0", "--config", str(path)], extra

    mode = f"{width}x{height}@{refresh_mhz / 1000:.3f}"
    if name == "niri":
        path = root / "niri.kdl"
        path.write_text(f'''output "{connector}" {{
    mode "{mode}"
    scale {scale}
}}
debug {{
    disable-direct-scanout
    render-drm-device "{render_node}"
}}
''' + '''hotkey-overlay { skip-at-startup; }
xwayland-satellite { off; }
window-rule {
    open-maximized false
    open-maximized-to-edges false
}
layout {
    gaps 0
    default-column-width { proportion 0.5; }
    center-focused-column "on-overflow"
}
''')
        return ["niri", "--config", str(path)], {}

    if name == "hyprland":
        path = root / "hyprland.lua"
        # The scrolling layout's directional window.move joins a column;
        # swapcol reorders columns while keeping the same client focused.
        path.write_text(f'''hl.monitor({{ output = "{connector}", mode = "{mode}", position = "0x0", scale = "{scale}" }})
''' + '''hl.config({
    debug = { disable_scale_checks = true },
    general = { layout = "scrolling", gaps_in = 0, gaps_out = 0, border_size = 0 },
    scrolling = {
        column_width = 0.5, focus_fit_method = 0, fullscreen_on_one_column = false,
        wrap_focus = false, wrap_swapcol = false,
    },
    input = { follow_mouse = 0 },
    xwayland = { enabled = false },
    ecosystem = { no_update_news = true, no_donation_nag = true },
    misc = {
        disable_hyprland_logo = true, disable_splash_rendering = true,
        disable_hyprland_guiutils_check = true, disable_watchdog_warning = true,
    },
})
''')
        device = Path("/sys/class/drm") / Path(render_node).name / "device/drm"
        primary, = device.glob("card[0-9]*")
        return ["Hyprland", "--config", str(path)], {
            "HYPRLAND_NO_SD_VARS": "1", "HYPRLAND_NO_SD_NOTIFY": "1",
            "AQ_DRM_DEVICES": f"/dev/dri/{primary.name}",
        }

    raise ValueError(f"unknown compositor: {name}")


def _one(items, what):
    if not items:
        raise BlockingIOError(f"waiting for {what}")
    if len(items) != 1:
        raise ValueError(f"expected one {what}, got {len(items)}")
    return items[0]


def native_output(env):
    native = json.loads(check_output(["yam", "snapshot"], env=env, timeout=3))["native"]
    head = _one(native["outputs"], "native output")
    if not native["active"] or not head["presented_frame"]:
        raise BlockingIOError("waiting for an active native output")
    return head


def _yambaru(env):
    record = json.loads(check_output(["yam", "desktop"], env=env, timeout=3))
    state = record["state"]
    output = _one(state["outputs"], "desktop output")
    head = native_output(env)
    view, shown = output["displayed"], head.get("workspace")
    if not view or not shown:
        raise BlockingIOError("waiting for a presented workspace")
    if head.get("timing_fallback"):
        raise ValueError(f"requested mode unavailable: {head['timing_fallback']}")
    # These are independent queries. Do not pair an old desktop with a new
    # output receipt if the workspace changed between the two commands.
    key = view["workspace"]
    if output["connector"] != head["connector"] or any(shown[k] != key[k] for k in key):
        raise BlockingIOError("desktop and native workspace differ")
    spaces = output["workspaces"]
    number, = (i for i, ws in enumerate(spaces, 1) if ws["key"] == key)
    focused = None
    windows = set()
    for ws in spaces:
        for placement in ws["placements"]:
            window = placement["window"]
            identity = f"{record['epoch']}:{window['slot']}:{window['generation']}"
            windows.add(identity)
            if placement["focused"] and state["keyboard"] == output["key"]:
                focused = identity
    return dict(
        connector=head["connector"], width=head["width"], height=head["height"],
        refresh_mhz=head["refresh_mhz"], scale=head["scale"], workspace=number,
        workspace_sequence=shown["switches"], workspace_mode=shown["mode"],
        focused=focused, windows=sorted(windows), fullscreen=None,
        presented_frame=head["presented_frame"], backend=head["backend"], driver=head["driver"],
        drm_primary=head.get("drm_primary"), drm_render=head.get("drm_render"),
        cross_device=head["cross_device"], signal=head["signal"], timing=head.get("timing"),
    )


def _niri(env):
    def query(command):
        return json.loads(check_output(["niri", "msg", "--json", command], env=env, timeout=3))

    output = _one([o for o in query("outputs").values() if o["current_mode"] is not None],
                  "active niri output")
    mode = output["modes"][output["current_mode"]]
    space = _one([w for w in query("workspaces") if w["is_focused"]], "focused workspace")
    windows = query("windows")
    focused = next((w for w in windows if w["is_focused"]), None)
    if not output["logical"] or space["output"] != output["name"] or (
        focused and focused["workspace_id"] != space["id"]
    ):
        raise BlockingIOError("niri workspace transition")
    return dict(
        connector=output["name"], width=mode["width"], height=mode["height"],
        refresh_mhz=mode["refresh_rate"], scale=output["logical"]["scale"], workspace=space["idx"],
        focused=str(focused["id"]) if focused else None,
        windows=sorted(str(w["id"]) for w in windows), fullscreen=None,
    )


def _hyprland(env):
    # v0.57.2 dispatches these together and separates JSON replies with
    # three newlines (src/ipc/s1/S1.cpp). stableId is not the window address.
    raw = check_output(["hyprctl", "-j", "--batch", "monitors;clients;activewindow;configerrors"],
                       env=env, timeout=3)
    outputs, clients, active, errors = map(json.loads, raw.split(b"\n\n\n"))
    # The 0.57 IPC line splitter returns [""] for an empty diagnostic.
    if any(errors):
        raise ValueError(f"Hyprland configuration rejected: {errors}")
    head = _one(outputs, "active Hyprland output")
    number = head["activeWorkspace"].get("id")
    if head["disabled"] or not head["dpmsStatus"] or number is None or (
        active and active["workspace"].get("id") != number
    ):
        raise BlockingIOError("Hyprland workspace transition")
    return dict(
        connector=head["name"], width=head["width"], height=head["height"],
        refresh_mhz=round(head["refreshRate"] * 1000), scale=head["scale"], workspace=number,
        focused=active.get("stableId"), windows=sorted(w["stableId"] for w in clients if w["mapped"]),
        fullscreen=active["fullscreen"] == 2 if active else None,
    )


def session_env(name: str, env: dict[str, str]) -> dict[str, str]:
    """Resolve sockets only in this private runtime, never an ambient endpoint."""
    runtime = Path(env["XDG_RUNTIME_DIR"])
    display = Path(env["WAYLAND_DISPLAY"]).name
    if name in ("yambaru", "vulkan"):
        socket = runtime / "yambaru.sock"
        if not socket.is_socket():
            raise BlockingIOError("waiting for Yambaru IPC")
        return dict(env, YAMBARU_SOCKET=str(socket))
    if name == "niri":
        sockets = [p for p in runtime.glob(f"niri.{display}.*.sock") if p.is_socket()]
        socket = _one(sockets, "niri IPC socket")
        return dict(env, NIRI_SOCKET=str(socket))
    if name == "hyprland":
        instances = [lock.parent.name for lock in (runtime / "hypr").glob("*/hyprland.lock")
                     if lock.read_text().splitlines()[1:] == [display]
                     and (lock.parent / ".socket.sock").is_socket()]
        signature = _one(instances, "Hyprland instance")
        return dict(env, HYPRLAND_INSTANCE_SIGNATURE=signature)
    raise ValueError(f"unknown compositor: {name}")


def inspect_desktop(name, env):
    return {"yambaru": _yambaru, "vulkan": _yambaru, "niri": _niri, "hyprland": _hyprland}[name](env)


# No host-wide virtual keyboard. Each command goes to one private desktop:
# the fixture socketpair (balanced shortcut), or the named compositor's IPC.
COMMANDS = {
    "swap-left": (b"L", "move-column-left", 'layout("swapcol l")'),
    "swap-right": (b"R", "move-column-right", 'layout("swapcol r")'),
    "focus-left": (b"l", "focus-column-left", 'layout("focus l")'),
    "focus-right": (b"r", "focus-column-right", 'layout("focus r")'),
    "fullscreen": (b"f", "fullscreen-window", 'window.fullscreen()'),
    "restore": (b"f", "fullscreen-window", 'window.fullscreen()'),
    "move-workspace": (b"d", "move-window-to-workspace-down", 'window.move({ workspace = "r+1", follow = true })'),
    "workspace-up": (b"u", "focus-workspace-up", 'focus({ workspace = "r-1" })'),
    "workspace-down": (b"n", "focus-workspace-down", 'focus({ workspace = "r+1" })'),
}


def dispatch(name, action, env, channel):
    chord, niri, hypr = COMMANDS[action]
    if channel is not None:
        channel.sendall(chord)
    elif name == "niri":
        check_output(["niri", "msg", "action", niri], env=env, timeout=3)
    elif name == "hyprland":
        reply = check_output(["hyprctl", "dispatch", "hl.dsp." + hypr], env=env, timeout=3)
        if reply.strip() != b"ok":
            raise ValueError(f"{action}: {reply!r}")
    else:
        raise ValueError("missing profile socket")
