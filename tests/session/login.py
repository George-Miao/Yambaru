"""Run the NixOS session entry as pilot, clean and with generated and local settings."""

from configparser import ConfigParser
import json
import os
from pathlib import Path
import re
from subprocess import Popen, check_output, run
import sys
from time import monotonic, sleep

from evdev import UInput, ecodes as e

from desktop import (
    FORBIDDEN, KEYS, PID, aim_pointer, binding, capture, chord, desktop, empty_tail, framed, idle_head,
    inventory, keyboard_enter, quit_with_terminal, released, startup,
)
from devices import check_udev
from native import devices, key
from navigation import identity
from pad import open_pad
from panel import SINGLE_TOUCH, TABLET, contact, open_tablet, pen_report
from session import (
    INSTALLED_PID, LOG, RUNTIME, check_signal, clients, diagnostic, lifecycle, pilot, presented, seat,
    scanout, single_head, snapshot, start,
)


INSTALLED = Path("/etc/session-test")
CONFIG = Path("yambaru/config.toml")
XDG = RUNTIME / "user settings"
PLACEMENT = RUNTIME / "placement"
PANEL = "Yambaru Login Touchscreen"
PANEL_PATH = "pci-0000:00:14.0-usb-0:2:1.0"


def publish_pid(pid):
    # The tty shell initially publishes its own PID. Replace it without
    # truncating a live file, then signal which inode belongs to this Exec.
    pending = PID.with_suffix(".pid.new")
    with pending.open("x") as stream:
        stream.write(str(pid))
    pending.replace(PID)
    INSTALLED_PID.hardlink_to(PID)


def launch(command, env):
    with Popen(command, env=env) as daemon:
        publish_pid(daemon.pid)
        status = daemon.wait(timeout=60)
    assert status == 0, status
    released()
    INSTALLED_PID.unlink()
    print("desktop: clean exit", flush=True)


def login(connector):
    assert os.getuid() == 1000 and os.ttyname(0) == "/dev/tty1"
    entry = ConfigParser(interpolation=None)
    entry.read(INSTALLED / "yambaru.desktop")
    # The session publishes one absolute executable, never a shell command.
    command = [entry["Desktop Entry"]["Exec"]]
    assert Path(command[0]).is_absolute()
    env = dict(os.environ, DISPLAY=":99", WAYLAND_DISPLAY="stale", WAYLAND_SOCKET="99",
               XDG_SESSION_TYPE="tty", XDG_CURRENT_DESKTOP="stale",
               XDG_SESSION_DESKTOP="stale", DESKTOP_SESSION="stale")
    env.pop("XDG_CONFIG_HOME", None)
    fallback = Path.home() / ".config" / CONFIG
    assert not fallback.exists()
    launch(command, env)

    # The default path must not be ignored when present but invalid. Leave it
    # in place for the second login to prove that the XDG path takes priority.
    fallback.parent.mkdir(parents=True, exist_ok=True)
    fallback.write_text('version = 1\n[outputs.DP-1]\nmode = "hdr"\nwhite_nits = 0\n' + startup(FORBIDDEN))
    rejected = run(command, env=env, capture_output=True, text=True, timeout=5)
    assert rejected.returncode > 0 and "white_nits" in rejected.stderr, rejected
    assert "WAYLAND_DISPLAY=" not in rejected.stdout
    released()
    print("session: rejected invalid fallback profile", rejected.stderr, flush=True)
    settings = XDG / CONFIG.parent
    settings.mkdir(parents=True)
    for name in (CONFIG.name, "base.toml"):
        (settings / name).symlink_to(INSTALLED / name)
    env["XDG_CONFIG_HOME"] = str(XDG)
    with open("/run/start-yambaru") as gate:
        assert gate.readline().strip() == connector
    launch(command, env)

    # Do not write through either of the generated settings links.
    config = PLACEMENT / CONFIG
    config.parent.mkdir(parents=True)
    env["XDG_CONFIG_HOME"] = str(PLACEMENT)
    for profile in (
        rule_profile(31, f'output = "{connector}"', connector),
        rule_profile(31, f'output = "{connector}"', connector, scale=1.5, rotation=90),
        panel_profile(connector),
    ):
        config.write_text(profile)
        with open("/run/start-yambaru") as gate:
            assert gate.readline().strip() == connector
        launch(command, env)


def check_environment():
    # Inspect the installed Exec's process, not just its clients: the
    # compositor independently sanitizes its own children's environments.
    process = Path("/proc") / PID.read_text()
    values = (process / "environ").read_bytes().split(b"\0")
    env = dict(value.split(b"=", 1) for value in values if value)
    assert env[b"XDG_CURRENT_DESKTOP"] == b"Yambaru"
    assert env[b"XDG_SESSION_DESKTOP"] == env[b"DESKTOP_SESSION"] == b"yambaru"
    assert env[b"XDG_SESSION_TYPE"] == b"wayland"
    assert {b"DISPLAY", b"WAYLAND_DISPLAY", b"WAYLAND_SOCKET"}.isdisjoint(env)


def request_reload(error=None):
    # Give the CLI its full five-second deadline. Neither an exit code nor
    # EOF alone confirms a decision; require one correlated, bounded reply.
    result = run(["yam", "reload"], capture_output=True, timeout=7, **pilot())
    assert result.returncode == (1 if error else 0)
    assert result.stdout.endswith(b"\n") and result.stdout.count(b"\n") == 1
    reply = json.loads(result.stdout)
    if error:
        messages = {
            "unavailable": (b"Reload unavailable. Check that the desktop is unlocked and IPC "
                            b"reload was enabled at startup.\n"),
            "rejected": (b"Reload rejected. Previous settings retained. Check the profile and "
                         b"includes; some changes require restarting the session.\n"),
        }
        assert reply == {"version": 1, "id": 1, "type": "error", "error": error}
        assert result.stderr == messages[error]
        return None
    assert not result.stderr
    epoch = reply["epoch"]
    assert type(epoch) is int
    assert reply == {"version": 1, "id": 1, "type": "reloaded", "epoch": epoch}
    return epoch


def scaled_state(rate, epoch=None):
    # Read exactly once after each decision, retaining the envelope to
    # compare the receipt against the live session, not a cached epoch.
    reply = json.loads(check_output(["yam", "snapshot"], timeout=3, **pilot()))
    assert reply["type"] == "snapshot"
    if epoch is not None:
        assert reply["epoch"] == epoch
    state = reply["native"]
    assert "output" not in state and isinstance(state["outputs"], list)
    head = single_head(state)
    check_signal(head)
    assert head["backend"] == "pixman" and head.get("drm_render") is None, head
    assert head["cross_device"] is False, head
    assert head["scale"] == 1.5 and (head["width"], head["height"]) == (1280, 720), head
    assert state["keyboard"]["repeat_rate_hz"] == rate
    assert state["keyboard"]["repeat_delay_ms"] == 325
    workspace = head["workspace"]
    focus = state["seat"]["focus"]
    assert focus is not None
    return (reply["epoch"], head["connector"], head["generation"],
            workspace["slot"], workspace["generation"], focus)


def replace_base(profile):
    # Replace the relative include as pilot. Never write through a store link.
    run(["sh", "-eu", "-c", '''
        cd "$1"
        if [ "$2" = restore ]; then
            ln -s "$3" base.new
        else
            cat > base.new
        fi
        mv -T base.new base.toml
    ''', "reload", str(XDG / CONFIG.parent), "restore" if profile is None else "update",
         str(INSTALLED / "base.toml")], input=profile, text=True, check=True, **pilot())


def hup_base(profile, reason=""):
    replace_base(profile)
    offset = LOG.stat().st_size
    run(["sh", "-eu", "-c", 'kill -HUP "$(cat "$XDG_RUNTIME_DIR/yambaru.pid")"'],
        check=True, **pilot())
    line = diagnostic(offset, "yambaru: config reload ")
    assert f"yambaru: config reload rejected: {reason}" in line


def replace_terminal(keyboard, head):
    active = scaled_state(31)
    epoch, _, original, terminal = inventory(head)
    chord(keyboard, e.KEY_Y)
    shown = idle_head(head["presented_frame"], focused=True, ready=lambda: framed("settings-viewer"))
    current, _, (home, tail), viewer = inventory(shown)
    assert current == epoch and viewer != terminal
    assert home["key"] == original[0]["key"] and tail == original[1]
    old, child = home["placements"]
    assert old["window"] == terminal and child["window"] == viewer
    for flag in ("displayed", "controller", "focused"):
        assert not old[flag] and child[flag]

    entered = keyboard_enter("from-settings")
    chord(keyboard, e.KEY_Q)
    assert "xdg_toplevel" in diagnostic(0, ".close()", RUNTIME / "settings-viewer.trace")
    resumed = idle_head(shown["presented_frame"], focused=True, ready=entered)
    assert inventory(resumed)[2:] == (original, terminal)
    assert scaled_state(31) == active
    trace = RUNTIME / "from-settings.trace"
    offset = trace.stat().st_size
    for down in (True, False):
        key(keyboard, e.KEY_A, down)
    released_key = re.compile(rf"wl_keyboard[@#]\d+\.key\(\d+, \d+, {e.KEY_A}, 0\)".encode())
    idle_head(None, focused=True, ready=lambda: released_key.search(trace.read_bytes(), offset))
    print("session: generated replacement presented settings-viewer and returned keyboard to from-settings")


def confirmed_reload(mouse):
    active = scaled_state(31)
    trace = RUNTIME / "from-settings.trace"
    surface = re.search(r"wl_keyboard[@#]\d+\.enter\(\d+, (wl_surface[@#]\d+),", trace.read_text())[1]
    # Park inside the terminal's rectangular bounds, outside the large
    # corner generated by Home Manager. Only change the scene from here.
    state = seat()
    for delta in (-4000, 16):
        for axis in (e.REL_X, e.REL_Y):
            mouse.write(e.EV_REL, axis, delta)
        mouse.syn()
        state = seat(lambda s: s["motions"] > state["motions"])
    point = state["pointer"]
    assert all(0 < value < 50 for value in point), point

    def corner(event, offset, frame):
        pattern = re.compile(rf"wl_pointer[@#]\d+\.{event}\(\d+, {surface}[,)]".encode())
        desktop(frame, focused=True, ready=lambda: pattern.search(trace.read_bytes(), offset))
        assert seat()["pointer"] == point

    def base(rate, enabled="true", pick="false", color="false", node=191, lease="true"):
        return (f"version = 1\n[desktop]\nipc_reload = {enabled}\nipc_pick = {pick}\n"
                f"drm_lease = {lease}\n"
                f'render_node = "/dev/dri/renderD{node}"\n'
                f"ipc_pick_color = {color}\n"
                f"[keyboard]\nrepeat_rate_hz = {rate}\n")

    square = '[[scene.window.rules]]\napp_id = "from-settings"\nradius = 0\n'
    replace_base(base(37) + square)
    offset = trace.stat().st_size
    frame = single_head(snapshot())["presented_frame"]
    epoch = request_reload()
    assert scaled_state(37, epoch) == active
    corner("enter", offset, frame)
    print("session: confirmed relative include applied at 37 Hz and square corner")

    # Malformed, conflicting and startup-only settings must reject the
    # entire update, including the rate and the corner under the pointer.
    for invalid in (
        base(38) + "bindings = [\n",
        base(38, '"true"'),
        base(38) + square + '[[scene.window.rules]]\napp_id = "from-settings"\nradius = 200\n',
        base(38) + '[outputs.DP-3]\nmode = "sdr"\nscale = 1.25\n',
    ):
        replace_base(invalid)
        request_reload("rejected")
        assert scaled_state(37) == active

    # Neither an independent HUP nor IPC may change startup eligibility.
    for profile in (base(38, node=190), base(38, lease="false")):
        hup_base(profile, "output policy cannot change during a native session")
        assert scaled_state(37) == active
        request_reload("rejected")
        assert scaled_state(37) == active
    for command, setting, profile in [
        ("pick-window", "ipc_pick", base(38, pick="true")),
        ("pick-color", "ipc_pick_color", base(38, color="true")),
    ]:
        hup_base(profile, f"changing desktop.{setting} requires restart")
        request_reload("rejected")
        assert scaled_state(37) == active
        disabled = run(["yam", command], capture_output=True, timeout=3, **pilot())
        assert disabled.returncode == 1 and json.loads(disabled.stdout) == {
            "version": 1, "id": 1, "type": "error", "error": "unavailable",
        }
    hup_base(base(38, "false"), "changing desktop.ipc_reload requires restart")
    assert scaled_state(37) == active
    request_reload("rejected")
    assert scaled_state(37) == active
    replace_base(None)
    offset = trace.stat().st_size
    frame = single_head(snapshot())["presented_frame"]
    epoch = request_reload()
    assert scaled_state(31, epoch) == active
    corner("leave", offset, frame)
    print("session: retained 37 Hz on rejection, restored generated 31 Hz through IPC")
    print("session: restored the rounded terminal corner without moving the pointer")


def rollback(mouse):
    active = scaled_state(31)
    # Smithay rounds 1280x720 up to 854x480 at 1.5x. Exercise the logical
    # boundary as well as checking the scale advertised in the snapshot.
    before = seat()
    for axis in (e.REL_X, e.REL_Y):
        mouse.write(e.EV_REL, axis, 4000)
    mouse.syn()
    x, y = seat(lambda s: s["motions"] > before["motions"])["pointer"]
    assert 853 < x < 854 and 479 < y < 480, (x, y)

    hup_base("version = 1\n[keyboard]\nrepeat_rate_hz = 5\nbindings = [\n")
    assert scaled_state(31) == active


def rule_profile(rate, effect, connector, *, scale=1, refresh=60000, rotation=0,
                 mode="sdr", white_nits=203, kelvin=6500, vrr="off", direct=False, tearing=False):
    foot = ["foot", "--app-id=placed"]
    return f'''version = 1
[outputs."{connector}"]
timing = {{ width = 1920, height = 1080, refresh_mhz = {refresh} }}
mode = "{mode}"
white_nits = {white_nits}
scale = {scale}
rotation = {rotation}
temperature_kelvin = {kelvin}
vrr = "{vrr}"
direct_scanout = {str(direct).lower()}
allow_tearing = {str(tearing).lower()}
[keyboard]
repeat_rate_hz = {rate}
{startup(foot)}
[[desktop.rules]]
app_id = "placed"
{effect}
{binding(e.KEY_ENTER, foot)}
[[keyboard.bindings]]
code = {e.KEY_P}
modifiers = ["super", "shift"]
action = "screenshot-output"

[[keyboard.bindings]]
code = {e.KEY_B}
modifiers = ["super"]
action = "previous-workspace"

[[keyboard.bindings]]
code = {e.KEY_F}
modifiers = ["super"]
action = "quit"
'''


def reload_rules(profile, expected):
    offset = LOG.stat().st_size
    run(["sh", "-eu", "-c", '''
        cd "$1"
        cat > config.new
        mv config.new config.toml
        kill -HUP "$(cat "$XDG_RUNTIME_DIR/yambaru.pid")"
    ''', "reload", str(PLACEMENT / CONFIG.parent)],
        input=profile, text=True, check=True, **pilot())
    assert f"yambaru: config reload {expected}" in diagnostic(offset, "yambaru: config reload ")


def running_head(expected):
    # The shared snapshot checker assumes the fixed startup policy.
    reply = json.loads(check_output(["yam", "snapshot"], timeout=3, **pilot()))
    assert reply["type"] == "snapshot"
    state = reply["native"]
    assert state["active"] and "output" not in state
    head = single_head(state)
    assert (head["connector"], head["generation"]) == expected["head"]
    return state, head


def quiet_frame(expected):
    # Pixman has one outstanding flip at most. Require an unchanged receipt
    # across two matching VKMS vblanks, not just workspace mode = idle.
    deadline = monotonic() + 8
    _, head = running_head(expected)
    while monotonic() < deadline:
        frame = head["presented_frame"]
        scanout()
        _, head = running_head(expected)
        if frame is not None and head["presented_frame"] == frame and head["signal"]["settled"]:
            return frame
    raise TimeoutError("no quiescent pre-reload scanout")


def signal_frame(mode, white_nits, after, expected):
    deadline = monotonic() + 8
    while monotonic() < deadline:
        state, head = running_head(expected)
        signal = head["signal"]
        assert signal["requested"] == mode and signal["sdr_white_nits"] == white_nits
        assert signal["target"] == "sdr"
        assert signal["link_bpc"] is None and signal["peak_nits"] is None
        if signal["settled"] is True:
            assert head["presented_frame"] is not None and head["presented_frame"] > after
            assert signal["presented"] == "sdr" and signal["format"] == "XR24"
            assert signal["fallback_reason"] == (None if mode == "sdr" else "edid")
            assert signal["errno"] is None
            assert head["workspace"]["mode"] == "idle"
            assert identity(head["workspace"]) == expected["home"]
            assert state["seat"]["focus"] == expected["root"]
            assert state["keyboard"]["repeat_rate_hz"] == 32
            assert state["seat"]["initial_placement"]["workspace"] == "new"
            return head
        assert signal["settled"] is False
        sleep(0.01)
    raise TimeoutError(f"no verified {mode}/{white_nits} frame after {after}")


def placement(keyboard):
    start(export=False, timing=(1920, 1080, 60000))
    check_environment()
    first = {"output": "matched", "workspace": "current", "floating": False}
    later = {"output": "default", "workspace": "new", "floating": False}
    frame = None

    def shown(effect, rate, previous=None, *, after_reload=False):
        nonlocal frame

        def ready(state):
            if not presented(state, frame if previous else None):
                return False
            head = single_head(state)
            seat = state["seat"]
            return (head["workspace"]["mode"] == "idle" and not seat["keys_down"]
                    and state["keyboard"]["repeat_rate_hz"] == rate
                    and seat["focus"] is not None
                    and (effect is None or "initial_placement" in seat)
                    and (not previous or seat["focus"] != previous["root"]))

        # A completed reload must already enforce the policy on the first
        # explicit snapshot. Do not poll until a misplaced receipt disappears.
        if after_reload:
            state = snapshot()
            assert ready(state)
        else:
            state = snapshot(ready)
        head = single_head(state)
        frame = head["presented_frame"]
        if effect is None:
            assert "initial_placement" not in state["seat"]
        else:
            assert state["seat"]["initial_placement"] == effect
        return {
            "head": (head["connector"], head["generation"]),
            "home": identity(head["workspace"]),
            "root": state["seat"]["focus"],
        }

    initial = shown(first, 31)
    # A valid local profile alone grants no IPC reload; HUP still works.
    request_reload("unavailable")
    connector, _ = initial["head"]
    assert single_head(snapshot())["vrr"]["inactive_reason"] == "disabled"
    assert single_head(snapshot())["direct_scanout"] == dict(
        requested=False, active=False, allow_tearing=False, async_active=False, reason="disabled")

    # Software scanout never advertises an asynchronous flip. Rejecting
    # a conflicting refresh policy must preserve the last valid permission.
    permitted = rule_profile(32, 'workspace = "new"', connector, direct=True, tearing=True)
    reload_rules(permitted, "accepted")
    fallback = dict(requested=True, active=False, allow_tearing=True, async_active=False, reason="software")
    assert single_head(snapshot())["direct_scanout"] == fallback
    reload_rules(rule_profile(32, 'workspace = "new"', connector, direct=True, tearing=True, vrr="always"),
                 "rejected:")
    assert single_head(snapshot())["direct_scanout"] == fallback

    def running(mode, white_nits):
        return (rule_profile(32, 'workspace = "new"', connector, mode=mode, white_nits=white_nits,
                             vrr="always", direct=True) + "\n[scene.window]\nmotion.reduced = true\n")

    active = running("sdr", 203)
    reload_rules(active, "accepted")
    fixed = single_head(snapshot())["vrr"]
    assert fixed["requested"] == "always" and fixed["inactive_reason"] == "unsupported"
    assert not (fixed["capable"] or fixed["active"] or fixed["pending"])
    software = single_head(snapshot())["direct_scanout"]
    assert software == dict(requested=True, active=False, allow_tearing=False, async_active=False,
                            reason="software")
    assert shown(first, 32, after_reload=True) == initial
    chord(keyboard, e.KEY_ENTER)
    second = shown(later, 32, initial)

    def controls(head):
        assert head["temperature_kelvin"] == 6500 and head["vrr"] == fixed
        assert head["direct_scanout"] == software

    # No input or other settings change between flips. Isolate mode alone
    # and white alone even though VKMS must stay in SDR for both.
    for mode, white in (("hdr", 180), ("auto", 180), ("auto", 203), ("sdr", 203)):
        baseline = quiet_frame(second)
        reload_rules(running(mode, white), "accepted")
        head = signal_frame(mode, white, baseline, second)
        controls(head)
        frame = head["presented_frame"]

    # Valid changes to signal, repeat, placement and privacy must all roll
    # back when the same transaction attempts to rescale a running output.
    protect = '\n[scene]\nprivate_apps = ["placed"]\n'
    clear = "\n[scene]\nprivate_apps = []\n"
    rejected = rule_profile(33, "floating = true", connector, scale=1.5, kelvin=3000,
                            mode="hdr", white_nits=180)
    reason = "rejected: output policy cannot change during a native session"
    reload_rules(rule_profile(33, "floating = true", connector, refresh=59940) + protect, reason)
    assert shown(later, 32, after_reload=True) == second
    reload_rules(rejected + protect, reason)
    controls(single_head(snapshot()))
    assert shown(later, 32, after_reload=True) == second
    chord(keyboard, e.KEY_ENTER)
    third = shown(later, 32, second)
    assert initial["head"] == second["head"] == third["head"]
    assert len({initial["home"], second["home"], third["home"]}) == 3
    assert len({initial["root"], second["root"], third["root"]}) == 3

    # A standing window keeps its original home and first-map decision.
    # Only the accepted clear may make the receipt visible again.
    reload_rules(active + protect, "accepted")
    assert shown(None, 32, after_reload=True) == third
    reload_rules(rejected + clear, reason)
    assert shown(None, 32, after_reload=True) == third
    reload_rules(active + clear, "accepted")
    assert shown(later, 32, after_reload=True) == third
    print("session: protected, retained and restored the focused placement receipt")

    # Navigate back through both actual homes. An unchanged historical
    # receipt alone would not detect an existing window silently moving.
    current = third
    for prior, effect in ((second, later), (initial, first)):
        chord(keyboard, e.KEY_B)
        current = shown(effect, 32, current)
        assert current == prior
    print("session: confirmed distinct foot homes and retained placement after rejected reload")

    # Reacquire immediately after a mixed rejection. No accepted reload
    # may repair leaked settings before hotplug and VT return consume them.
    reload_rules(rejected + protect, reason)
    assert shown(first, 32, after_reload=True) == initial
    for _ in range(3):
        lifecycle()
        desktop(None, focused=True)
        state = snapshot()
        head = single_head(state)
        assert head["connector"] == connector and head["generation"] > initial["head"][1]
        assert head["signal"]["settled"] is True
        controls(head)
        assert state["seat"]["focus"] == initial["root"]
    print("session: live hdr/auto fell back to SDR/XR24 (edid), restored sdr/203 survived hotplug and VT")
    path, _ = capture(keyboard, e.KEY_LEFTSHIFT, (1920, 1080))
    path.unlink()
    print("session: timing 1920x1080 survived rejected reload, hotplug and VT return")
    offset = LOG.stat().st_size
    chord(keyboard, e.KEY_F)
    print(diagnostic(offset, "desktop: clean exit"))


def portrait(keyboard, mouse):
    start(export=False, scale=1.5, timing=(1920, 1080, 60000), rotation=90)
    desktop(None, focused=True)
    current = snapshot()
    connector = single_head(current)["connector"]
    focus = current["seat"]["focus"]
    active = rule_profile(31, f'output = "{connector}"', connector, scale=1.5, rotation=90)
    cool = rule_profile(31, f'output = "{connector}"', connector, scale=1.5, rotation=90,
                        kelvin=10000, vrr="fullscreen")
    reload_rules(cool, "accepted")
    assert single_head(snapshot())["temperature_kelvin"] == 10000
    other = rule_profile(32, 'workspace = "new"', connector, scale=1.5, rotation=270)
    reload_rules(other, "rejected: output policy cannot change during a native session")
    assert snapshot()["keyboard"]["repeat_rate_hz"] == 31
    assert single_head(snapshot())["temperature_kelvin"] == 10000
    lifecycle()
    desktop(None, focused=True)
    head = single_head(snapshot())
    assert head["temperature_kelvin"] == 10000
    assert head["vrr"]["requested"] == "fullscreen" and head["vrr"]["inactive_reason"] == "unsupported"
    assert head["generation"] != single_head(current)["generation"]
    reload_rules(active, "accepted")
    restored = single_head(snapshot())
    assert restored["temperature_kelvin"] == 6500 and restored["vrr"]["inactive_reason"] == "disabled"
    print("session: unsupported adaptive refresh retained fixed scanout on reload and VT return")
    before = seat()
    assert before["focus"] == focus
    for axis in (e.REL_X, e.REL_Y):
        mouse.write(e.EV_REL, axis, 4000)
    mouse.syn()
    x, y = seat(lambda s: s["motions"] > before["motions"])["pointer"]
    assert 719 < x < 720 and 1279 < y < 1280, (x, y)

    # A separate Wayland client must see the underlying panel timing and
    # transform, but the rotated and scaled xdg-output logical dimensions.
    options = pilot()
    options["env"]["WAYLAND_DEBUG"] = "client"
    info = run(["wayland-info"], check=True, capture_output=True, text=True, timeout=5, **options)
    assert re.search(r"wl_output[@#]\d+\.geometry\([^\n]*, 1\)", info.stderr)
    assert re.search(r"wl_output[@#]\d+\.mode\(\d+, 1920, 1080, 60000\)", info.stderr)
    assert ".logical_size(720, 1280)" in info.stderr
    path, visible = capture(keyboard, e.KEY_LEFTSHIFT, (1080, 1920))
    assert any(high - low > 64 for low, high in visible)
    path.unlink()
    print("session: confirmed rotated geometry, pointer and upright capture after hotplug and VT return")
    offset = LOG.stat().st_size
    chord(keyboard, e.KEY_F)
    print(diagnostic(offset, "desktop: clean exit"))


def panel_profile(connector):
    return (f'version = 1\n[touchscreens."{PANEL_PATH}"]\noutput = "{connector}"\n'
            f'[touchscreens."{PANEL}"]\noutput = "DP-1"\n')


def panel_key(pair, keyboard):
    # Fence muted input on the same seat and check the actual keyboard owner.
    for down in (True, False):
        key(keyboard, e.KEY_G, down)
        pair.wait("key", client="A", key=e.KEY_G, pressed=down)


def panel_tap(pair, screen, keyboard, *, delivered):
    pair.events.clear()
    contact(screen, True)
    if delivered:
        pair.wait("touch_frame", client="A")
    contact(screen, False)
    if delivered:
        pair.wait("touch_frame", client="A")
    else:
        panel_key(pair, keyboard)
    pair.sync()
    events = [ev for ev in pair.events if ev["event"].startswith("touch_")]
    if not delivered:
        assert not events, events
        return
    assert [(ev["client"], ev["event"]) for ev in events] == [
        ("A", "touch_down"), ("A", "touch_frame"), ("A", "touch_up"), ("A", "touch_frame"),
    ], events
    down, _, up, _ = events
    assert down["toplevel"] and down["id"] == up["id"], events
    return down["x"], down["y"]


def panel_zoom(pair, screen, keyboard, mouse, profile):
    bindings = "".join(f'''
[[keyboard.bindings]]
code = {code}
modifiers = ["super"]
action = "{action}"
''' for code, action in ((e.KEY_PAGEUP, "zoom-in"), (e.KEY_PAGEDOWN, "zoom-out"),
                         (e.KEY_F4, "reset-zoom")))
    reload_rules(profile + bindings, "accepted")
    head = idle_head(None, focused=True)
    width, height = head["width"], head["height"]
    aim_pointer(mouse, (3 * width // 8, 3 * height // 8))
    anchor = seat()["pointer"]

    # The contact is centered in A's column, hence also in its fitted
    # buffer. Recover the fit from that unzoomed client-space midpoint.
    center = panel_tap(pair, screen, keyboard, delivered=True)
    destination = width / 4, height / 2
    fit = min(d / c for d, c in zip(destination, center))
    for code, zoom in ((e.KEY_PAGEUP, 2), (e.KEY_PAGEUP, 4),
                       (e.KEY_PAGEDOWN, 2), (e.KEY_F4, 1)):
        chord(keyboard, code)
        # Fence the chord on A, then request a fresh frame so an older
        # outstanding flip cannot satisfy the presentation barrier.
        panel_key(pair, keyboard)
        pair.send("frame")
        pair.wait("frame", client="A", id=0)
        actual = panel_tap(pair, screen, keyboard, delivered=True)
        for value, origin, pixel, pointer in zip(actual, center, destination, anchor):
            # The positive pan rounds half pixels up, not to nearest even.
            source = (pixel + int(pointer * (zoom - 1) + 0.5)) / zoom
            expected = origin + (source - pixel) / fit
            assert abs(value - expected) < 1, (zoom, actual, expected, anchor)
    reload_rules(profile, "accepted")
    print("session: touchscreen followed pointer-anchored 2x, 4x, 2x and reset to 1x")


def panel_stroke(pair, pen, keyboard, connector):
    profile = panel_profile(connector) + f'[tablets."{TABLET}"]\n'
    reload_rules(profile + 'output = "DP-1"\n', "accepted")
    before = seat()
    pair.events.clear()

    # The first proximity must discover the tool on both connections even
    # though the absent connector admits no input on the sole live head.
    pen_report(pen, 24576)
    for _ in range(2):
        pair.wait("tablet_ready")
    pen_report(pen, 24576, pressure=2048)
    pen_report(pen, 24576)
    pen_report(pen)
    panel_key(pair, keyboard)
    pair.sync()
    for name in ("tablet_device_ready", "tablet_ready"):
        assert sorted(ev["client"] for ev in pair.all(name)) == ["A", "B"]
    descriptions = {"tablet_added", "tablet_device_ready", "tablet_tool_added",
                    "tablet_type", "tablet_capability", "tablet_ready"}
    assert all(ev["event"] in descriptions for ev in pair.events if ev["event"].startswith("tablet_"))

    # These positions would hit B on an output map. A fresh proximity must
    # instead draw inside A, focused by the previous touchscreen tap.
    offset = len(pair.events)
    reload_rules(profile + 'target = "focused-window"\n', "accepted")

    def report(x, pressure=0):
        pen_report(pen, x, pressure=pressure)
        pair.wait("tablet_frame", client="A")

    report(24576)
    report(24576, 2048)
    report(20480, 2048)
    report(20480)
    report(None)
    panel_key(pair, keyboard)
    pair.sync()
    stroke = [ev for ev in pair.events[offset:] if ev["event"].startswith("tablet_")]
    assert all(ev["client"] == "A" for ev in stroke)
    assert [ev["event"] for ev in stroke] == [
        "tablet_in", "tablet_motion", "tablet_pressure", "tablet_frame",
        "tablet_motion", "tablet_pressure", "tablet_down", "tablet_frame",
        "tablet_motion", "tablet_pressure", "tablet_frame",
        "tablet_motion", "tablet_pressure", "tablet_up", "tablet_frame",
        "tablet_out", "tablet_frame",
    ]
    assert pair.one("tablet_in", "A")["toplevel"]
    hover, _, moved, _ = pair.all("tablet_motion")
    assert hover["x"] > moved["x"] > 0 and hover["y"] > 0
    initial, down, drag, up = [ev["value"] for ev in pair.all("tablet_pressure")]
    assert initial == up == 0 and 26000 < down < 36000 and 26000 < drag < 36000
    assert [(ev["client"], ev["key"], ev["pressed"]) for ev in pair.all("key")] == [
        ("A", e.KEY_G, True), ("A", e.KEY_G, False),
    ] * 2
    assert not any(ev["event"].startswith(("touch_", "pointer_", "axis", "keyboard_"))
                   or ev["event"] in ("motion", "relative", "button") for ev in pair.events)
    after = seat()
    for field in ("pointer", "motions", "presses", "releases", "focus"):
        assert after[field] == before[field], field


def panel_mapping(keyboard, mouse):
    # Enumerate before releasing the installed Exec, not as a hotplug.
    with UInput(SINGLE_TOUCH, name=PANEL, bustype=e.BUS_USB,
                input_props=[e.INPUT_PROP_DIRECT]) as screen, open_tablet() as pen:
        node = screen.device.path
        run(["udevadm", "wait", "--initialized=yes", "--timeout=10", node], check=True)
        check_udev(node, "ID_INPUT_TOUCHSCREEN=1", f"ID_PATH={PANEL_PATH}", "WL_OUTPUT=DP-2")
        start(export=False)
        check_environment()
        connector = single_head(snapshot())["connector"]
        with clients(devices=True) as pair:
            pair.send("frame")
            pair.wait("frame", client="A", id=0)
            pair.sync()
            assert sorted((ev["client"], ev["present"]) for ev in pair.all("touch_capability")) == [
                ("A", True), ("B", True),
            ]
            # The path beats the missing name target and hardware assignment.
            panel_tap(pair, screen, keyboard, delivered=True)
            by_name = f'version = 1\n[touchscreens."{PANEL}"]\noutput = "{connector}"\n'
            reload_rules(by_name + f'[touchscreens."{PANEL_PATH}"]\noutput = "DP-1"\n', "accepted")
            panel_tap(pair, screen, keyboard, delivered=False)
            reload_rules(by_name, "accepted")
            panel_tap(pair, screen, keyboard, delivered=True)
            # The connector named by WL_OUTPUT is absent. It must still
            # preempt automatic single-head selection. Restore as a control.
            reload_rules("version = 1\n", "accepted")
            panel_tap(pair, screen, keyboard, delivered=False)
            profile = panel_profile(connector)
            reload_rules(profile, "accepted")
            panel_tap(pair, screen, keyboard, delivered=True)
            panel_zoom(pair, screen, keyboard, mouse, profile)
            panel_stroke(pair, pen, keyboard, connector)
            head = idle_head(None, focused=True)
        empty_tail(head)
        print("session: single-touch path, name and hardware precedence on", connector)
        print("session: missing tablet output stayed silent; focused-window reload delivered pen pressure to A")
        offset = LOG.stat().st_size
        chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_Q)
        print(diagnostic(offset, "desktop: clean exit"))


def main():
    with devices(keys=KEYS) as (keyboard, mouse), open_pad():
        start(export=False)
        check_environment()
        frame = desktop(None, focused=False)
        request_reload("unavailable")
        quit_with_terminal(keyboard, frame)

        # Reuse the login FIFO only after the first supervisor observed a clean
        # quit. The configured session must focus a terminal without a shortcut.
        offset = LOG.stat().st_size
        start(export=False, scale=1.5, fallback="unavailable")
        assert "using display defaults" in diagnostic(offset, "Vulkan unavailable for /dev/dri/renderD191:")
        print("session: timing at 60001 millihertz fell back to 60000 without rounding")
        check_environment()
        head = idle_head(None, focused=True, ready=lambda: framed("from-settings"))
        print("session: generated profile presented foot", head["presented_frame"])
        info = check_output(["wayland-info"], text=True, timeout=5, **pilot())
        assert "interface: 'wl_output'" in info and "wp_drm_lease_device_v1" not in info
        print("session: leasing enabled, only the desktop output advertised on VKMS")
        replace_terminal(keyboard, head)
        confirmed_reload(mouse)
        rollback(mouse)
        # The accepted non-default quit binding came from the malformed file.
        offset = LOG.stat().st_size
        chord(keyboard, e.KEY_F)
        print(diagnostic(offset, "desktop: clean exit"))
        placement(keyboard)
        portrait(keyboard, mouse)
        panel_mapping(keyboard, mouse)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--login"]:
        login(sys.argv[2])
    else:
        main()
