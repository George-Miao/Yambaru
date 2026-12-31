"""Exercise the installed desktop on pilot's real PAM login in the guest."""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import stat
from subprocess import PIPE, Popen, check_output, run
import sys
from time import monotonic

from evdev import ecodes as e

from devices import KEYBOARD
from native import aim, devices, idle, key
from navigation import center_y, exercise, identity, receipt
from pad import open_pad
from session import (
    DISPLAY, LOG, RUNTIME, clients, diagnostic, lifecycle, pilot, presented,
    reload_profile, seat, single_head, snapshot, start,
)


KEYS = {e.EV_KEY: [
    *KEYBOARD[e.EV_KEY], e.KEY_LEFTMETA, e.KEY_F12, e.KEY_PAGEUP, e.KEY_PAGEDOWN,
    e.KEY_LEFT, e.KEY_RIGHT, e.KEY_UP, e.KEY_DOWN,
]}
FORBIDDEN = ["touch", str(RUNTIME / "forbidden")]
LAUNCHES = RUNTIME / "launches"
PID = RUNTIME / "yambaru.pid"
MANAGER = RUNTIME / "manager.globals"


def terminal(name, *, direct=False):
    # Trace only the disposable client. The public seat snapshot deliberately
    # omits application identities, and the launcher detaches standard IO.
    return ["sh", "-ec", '''
        cd "$XDG_RUNTIME_DIR"
        echo "$1 $$" >> launches
        test "$WAYLAND_DISPLAY" = yambaru-0
        test "$XDG_SESSION_TYPE" = wayland
        test -z "${DISPLAY+x}"
        test "${WAYLAND_SOCKET+x}" = "$2"
        if test -n "$2"; then
            test "$WAYLAND_SOCKET" -ge 3
            test -S "/proc/self/fd/$WAYLAND_SOCKET"
        fi
        export WAYLAND_DEBUG=client
        exec foot --app-id="$1" 2>"$1.trace"
    ''', "terminal", name, "x" if direct else ""]


def startup(command):
    return "\n[desktop]\nautostart = " + json.dumps([command]) + "\n"


def binding(code, command, *, extra=False):
    table = "extra_bindings" if extra else "bindings"
    return f'''
[[keyboard.{table}]]
code = {code}
modifiers = ["super"]
action = "spawn"
command = {json.dumps(command)}
'''


def released():
    assert not (RUNTIME / DISPLAY).exists() and not (RUNTIME / "yambaru.sock").exists()
    assert not (RUNTIME / "forbidden").exists()


def login(command):
    assert os.getuid() == 1000 and os.ttyname(0) == "/dev/tty1"
    base = RUNTIME / "output.toml"
    config = RUNTIME / "pads.toml"
    config.write_text(base.read_text() + startup(FORBIDDEN))
    rejected = run(command, capture_output=True, text=True, timeout=5)
    print(rejected.stderr)
    assert rejected.returncode > 0 and "[desktop] requires --desktop" in rejected.stderr
    released()

    # The same startup list survives every reload. Never re-run it on HUP,
    # connector replacement or return from a different virtual terminal.
    manager = ["/bin/sh", "-ec", '''
        cd "$XDG_RUNTIME_DIR"
        test "$WAYLAND_SOCKET" -ge 3
        echo "$$" >> manager.starts
        wayland-info > manager.tmp
        mv manager.tmp manager.globals
    ''']
    (RUNTIME / "manager.toml").write_text(
        "version = 1\ndesktop.clipboard_manager = " + json.dumps(manager) + "\n")
    base.write_text('include = ["manager.toml"]\n' + base.read_text() +
                    startup(terminal("startup")) + "ipc_pick = true\n")
    config.write_text(base.read_text())
    env = dict(os.environ, WAYLAND_DISPLAY="stale", DISPLAY=":99")
    with Popen([*command, "--desktop"], env=env) as daemon:
        PID.write_text(str(daemon.pid))
        status = daemon.wait(timeout=100)
    assert status == 0, status
    released()
    launches = LAUNCHES.read_text().splitlines()
    assert [line.split()[0] for line in launches] == ["startup", "viewer", "scratch-tile", "bound"], launches
    assert len((RUNTIME / "manager.starts").read_text().splitlines()) == 1
    print("desktop: clean exit", launches)


def chord(keyboard, *codes):
    keys = (e.KEY_LEFTMETA, *codes)
    for code in keys:
        key(keyboard, code, True)
    for code in reversed(keys):
        key(keyboard, code, False)


def framed(name, *, restored=None, size=None):
    path = RUNTIME / f"{name}.trace"
    if not path.exists():
        return False
    trace = path.read_text()
    if f'.set_app_id("{name}")' not in trace:
        return False
    # Match a callback requested by the keyboard-focused surface, not an
    # unrelated registry roundtrip, a cursor commit or an XDG configure.
    enter = re.search(r"wl_keyboard[@#]\d+\.enter\(\d+, (wl_surface[@#]\d+),", trace)
    if not enter:
        return False
    surface = enter[1]
    start = 0
    if restored or size:
        # An unchanged tile can reuse its last configure over a replug.
        # Reject stale geometry, and require a root callback requested
        # after the client acknowledged the size, not just a cursor blink.
        offset, height = restored if restored else (0, size[1])
        notices = re.compile(r"xdg_toplevel[@#]\d+\.configure\((\d+), (\d+),")
        serials = re.compile(r"(xdg_surface[@#]\d+)\.configure\((\d+)\)")
        start = None
        for offer in notices.finditer(trace, offset):
            if int(offer[2]) != height or (size and int(offer[1]) != size[0]):
                start = None
            elif start is None:
                # Foot can coalesce offers and ack only the later serial.
                serial = serials.search(trace, offer.end())
                if not serial:
                    return False
                ack = f"{serial[1]}.ack_configure({serial[2]})"
                index = trace.find(ack, serial.end())
                if index >= 0:
                    # A frame request applies to the next surface commit.
                    # Foot can request it before acking that same commit's
                    # configure. A callback from an older commit cannot count.
                    start = trace.rfind(f"{surface}.commit(", 0, index) + 1
        if start is None:
            return False
    frames = re.compile(rf"{surface}\.frame\(new id (wl_callback[@#]\d+)\)")
    for frame in frames.finditer(trace, start):
        if f"{frame[1]}.done(" in trace[frame.end():]:
            return True
    return False


def idle_head(after, *, focused, ready=lambda: True, retired=()):
    def settled(native):
        if not presented(native, after):
            return False
        workspace = single_head(native)["workspace"]
        seat = native["seat"]
        return (workspace["mode"] == "idle" and identity(workspace) not in retired and
                (seat["focus"] is not None) == focused and not seat["keys_down"] and ready())

    state = snapshot(settled)
    idle(state["seat"])
    return single_head(state)


def desktop(after, *, focused, ready=lambda: True):
    return idle_head(after, focused=focused, ready=ready)["presented_frame"]


def empty_tail(last, *others, ready=lambda: True):
    # Losing focus can precede the flip that replaces a pruned workspace.
    # Until its replacement presents, navigation still owns incoming keys.
    retired = {identity(head["workspace"]) for head in (last, *others)}
    head = idle_head(last["presented_frame"], focused=False, ready=ready, retired=retired)
    return head["presented_frame"]


def capture(keyboard, modifier, size):
    offset = LOG.stat().st_size
    chord(keyboard, modifier, e.KEY_P)
    return saved(offset, size)


def saved(offset, size):
    from PIL import Image
    prefix = "yambaru: screenshot saved: "
    path = Path(diagnostic(offset, prefix).split(prefix)[1].strip())
    assert path.parent == RUNTIME and path.match("yambaru-sdr-*.png")
    info = path.lstat()
    assert stat.S_ISREG(info.st_mode) and stat.S_IMODE(info.st_mode) == 0o600
    assert info.st_uid == 1000 and info.st_nlink == 1
    with Image.open(path) as image:
        assert image.format == "PNG" and image.mode == "RGBA"
        assert image.size == size and image.info["srgb"] in range(4), (image.size, size)
        assert image.getextrema()[3] == (255, 255)
        return path, image.getextrema()[:3]


def screenshots(keyboard):
    head = idle_head(None, focused=True, ready=lambda: framed("startup"))
    assert not list(RUNTIME.glob("yambaru-sdr-*.png"))
    size = (head["width"], head["height"])
    first, visible = capture(keyboard, e.KEY_LEFTSHIFT, size)
    assert any(high - low > 64 for low, high in visible), visible
    stamp = first.stat().st_mtime_ns
    reload_profile('\n[scene]\nprivate_apps = ["startup"]\n')
    second, hidden = capture(keyboard, e.KEY_LEFTSHIFT, size)
    assert hidden == ((13, 13), (18, 18), (23, 23)), hidden
    assert first != second and first.stat().st_mtime_ns == stamp
    assert set(RUNTIME.glob("yambaru-sdr-*.png")) == {first, second}
    reload_profile("")
    print("desktop: private sRGB screenshots exclude protected terminals")


def minimize(keyboard):
    before = idle_head(None, focused=True, ready=lambda: framed("startup"))
    epoch, revision, _, owner = inventory(before)
    chord(keyboard, e.KEY_H)
    hidden = idle_head(before["presented_frame"], focused=False)
    assert hidden["workspace"] == before["workspace"]

    def minimized():
        record = json.loads(check_output(["yam", "desktop"], timeout=3, **pilot()))
        assert record["epoch"] == epoch and record["revision"] > revision
        output, = record["state"]["outputs"]
        active = output["displayed"]["workspace"]
        assert identity(active) == identity(before["workspace"])
        window, = [p for ws in output["workspaces"] for p in ws["placements"]]
        assert window["window"] == owner and window["home"] and window["minimized"]
        assert not any(window[name] for name in ("displayed", "controller", "focused"))

    minimized()
    # An otherwise valid replacement must not strand the only application.
    no_keys = "[keyboard]\nbindings = []\n"
    offset = LOG.stat().st_size
    reload_profile(no_keys, valid=False)
    diagnostic(offset, "yambaru: config reload rejected: restore minimized windows")
    lifecycle()
    resumed = idle_head(None, focused=False)
    minimized()
    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_H)
    restored = idle_head(resumed["presented_frame"], focused=True)
    current, _, spaces, focused = inventory(restored)
    assert current == epoch and focused == owner
    assert all(not p.get("minimized") for ws in spaces for p in ws["placements"])
    reload_profile(no_keys)
    reload_profile("")
    print("desktop: minimized terminal survived rejected reload, hotplug and VT return")


def scratchpad(keyboard):
    before = idle_head(None, focused=True, ready=lambda: framed("startup"))
    epoch, _, spaces, owner = inventory(before)
    order = [ws["key"] for ws in spaces]

    def check(stored, shown):
        record = json.loads(check_output(["yam", "desktop"], timeout=3, **pilot()))
        assert record["epoch"] == epoch
        output, = record["state"]["outputs"]
        assert [ws["key"] for ws in output["workspaces"]] == order
        placement, = [p for ws in output["workspaces"] for p in ws["placements"]]
        assert placement["window"] == owner and placement["home"]
        assert placement.get("scratchpad", False) == stored
        assert placement.get("summoned", False) == shown
        assert not placement.get("minimized")
        for flag in ("displayed", "controller", "focused"):
            assert placement[flag] == (shown or not stored), flag

    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_MINUS)
    hidden = idle_head(before["presented_frame"], focused=False)
    check(True, False)
    offset = LOG.stat().st_size
    no_keys = "[keyboard]\nbindings = []\n"
    reload_profile(no_keys, valid=False)
    diagnostic(offset, "yambaru: config reload rejected: release scratchpads")
    chord(keyboard, e.KEY_MINUS)
    shown = idle_head(hidden["presented_frame"], focused=True)
    check(True, True)
    chord(keyboard, e.KEY_H)
    hidden = idle_head(shown["presented_frame"], focused=False)
    check(True, False)
    chord(keyboard, e.KEY_LEFTCTRL, e.KEY_MINUS)
    shown = idle_head(hidden["presented_frame"], focused=True)
    check(True, True)
    # Both states show the same focused terminal. Its pool membership
    # changes at the key press, before its restored layout reaches scanout.
    restored = (len((RUNTIME / "startup.trace").read_text()), before["height"])
    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_MINUS)
    idle_head(shown["presented_frame"], focused=True, ready=lambda: framed("startup", restored=restored))
    check(False, False)
    reload_profile(no_keys)
    reload_profile("")
    print("desktop: scratchpad recovered after rejected reload and returned home")


def keyboard_enter(name):
    trace = RUNTIME / f"{name}.trace"
    offset = trace.stat().st_size

    def entered():
        with trace.open("rb") as stream:
            stream.seek(offset)
            return re.search(rb"wl_keyboard[@#]\d+\.enter\(", stream.read())

    return entered


def named_scratchpad(keyboard):
    before = idle_head(None, focused=True, ready=lambda: framed("startup"))
    epoch, _, original, startup_window = inventory(before)
    home, tail = original
    starts = RUNTIME / "notes.starts"
    gate = RUNTIME / "notes.gate"
    # The same literal argv fails once, then holds the inherited connection
    # open without mapping until the guest has delivered the other presses.
    command = ["sh", "-ec", '''
        cd "$XDG_RUNTIME_DIR"
        test "$1" = 'literal $HOME *'
        test "$WAYLAND_DISPLAY" = yambaru-0
        test -z "${DISPLAY+x}"
        test "$WAYLAND_SOCKET" -ge 3
        test -S "/proc/self/fd/$WAYLAND_SOCKET"
        echo "$$" >> notes.starts
        if test ! -e notes.failed; then
            touch notes.failed
            exit 1
        fi
        mkfifo notes.gate
        timeout 15 sh -ec 'read -r token < notes.gate; test "$token" = go'
        export WAYLAND_DEBUG=client
        exec foot --app-id=notes 2>notes.trace
    ''', "scratchpad", "literal $HOME *"]
    reload_profile(f'''
[[keyboard.extra_bindings]]
code = {e.KEY_N}
modifiers = ["super"]
action = "scratchpad"
name = "notes"
command = {json.dumps(command)}
''')

    def check(head, shown=None):
        current, _, spaces, focused = inventory(head)
        assert current == epoch and identity(head["workspace"]) == identity(before["workspace"])
        if shown is None:
            assert spaces == original and focused == startup_window
            return
        active, empty = spaces
        assert active["key"] == home["key"] and empty == tail
        placements = active["placements"]
        assert len(placements) == 2
        pad, = [p for p in placements if p["window"] != startup_window]
        assert pad["home"] and pad["scratchpad"] and not pad.get("minimized")
        assert pad.get("summoned", False) == shown
        for flag in ("displayed", "controller", "focused"):
            assert pad[flag] == shown, flag
        assert focused == (pad["window"] if shown else startup_window)
        return pad["window"]

    chord(keyboard, e.KEY_N)
    idle_head(None, focused=True, ready=(RUNTIME / "notes.failed").is_file)
    failed, = starts.read_text().splitlines()
    check(idle_head(None, focused=True, ready=lambda: not (Path("/proc") / failed).exists()))

    def press():
        # A still-idle snapshot alone cannot prove a chord was processed.
        key(keyboard, e.KEY_LEFTMETA, True)
        key(keyboard, e.KEY_N, True)
        seat(lambda s: s["keys_down"] == 2)
        key(keyboard, e.KEY_N, False)
        key(keyboard, e.KEY_LEFTMETA, False)
        idle(seat(lambda s: not s["keys_down"]))

    # Reaping the process and observing the Wayland disconnect are separate.
    deadline = monotonic() + 5
    while not gate.is_fifo():
        if monotonic() >= deadline:
            raise TimeoutError("scratchpad retry after early exit")
        press()
    press()
    press()
    check(idle_head(None, focused=True))
    first, pid = starts.read_text().splitlines()
    assert first == failed
    process = Path("/proc") / pid
    assert process.stat().st_uid == 1000
    run(["sh", "-ec", 'echo go > "$XDG_RUNTIME_DIR/notes.gate"'],
        check=True, timeout=3, **pilot())
    head = idle_head(before["presented_frame"], focused=True, ready=lambda: framed("notes"))
    assert "foot" in (process / "exe").readlink().name
    window = check(head, True)

    def toggle(code, shown):
        nonlocal head
        # Both transitions leave a focused seat. Require a fresh enter on
        # the expected client, not just a newer flip from a blinking cursor.
        entered = keyboard_enter("notes" if shown else "startup")
        chord(keyboard, code)
        head = idle_head(head["presented_frame"], focused=True, ready=entered)
        assert check(head, shown) == window and process.exists()

    toggle(e.KEY_N, False)
    reload_profile("[keyboard]\nbindings = []\n", valid=False)
    toggle(e.KEY_N, True)
    toggle(e.KEY_N, False)
    toggle(e.KEY_N, True)
    toggle(e.KEY_N, False)
    reload_profile("")
    toggle(e.KEY_MINUS, True)
    chord(keyboard, e.KEY_Q)
    assert "xdg_toplevel" in diagnostic(0, ".close()", RUNTIME / "notes.trace")
    check(idle_head(head["presented_frame"], focused=True, ready=lambda: not process.exists()))
    assert starts.read_text().splitlines() == [failed, pid]
    print("desktop: named scratchpad retried, launched once and recovered via the pool")


def request_close(keyboard, name, head):
    line, = [row for row in LAUNCHES.read_text().splitlines() if row.startswith(name + " ")]
    process = Path("/proc") / line.split()[1]
    assert process.stat().st_uid == 1000
    print("presented foot", line, head["presented_frame"])
    chord(keyboard, e.KEY_Q)
    closed = diagnostic(0, ".close()", RUNTIME / f"{name}.trace")
    assert "xdg_toplevel" in closed, closed
    print(closed)
    return process


def close_terminal(keyboard, name, after=None):
    head = idle_head(after, focused=True, ready=lambda: framed(name))
    process = request_close(keyboard, name, head)
    return empty_tail(head, ready=lambda: not process.exists())


def desktop_record():
    record = json.loads(check_output(["yam", "desktop"], timeout=3, **pilot()))
    assert record["type"] == "desktop"
    output, = record["state"]["outputs"]
    return record, output


def inventory(head, *, at_home=True, layout=None):
    record, output = desktop_record()
    state = record["state"]
    assert output["connector"] == head["connector"] and state["keyboard"] == output["key"]
    assert identity(output["displayed"]["workspace"]) == identity(head["workspace"])
    if layout is not None:
        assert output["displayed"]["layout"] == layout, output["displayed"]
    spaces = output["workspaces"]
    owner, = [p for space in spaces for p in space["placements"] if p["focused"]]
    assert owner["displayed"] and owner["controller"] and owner["home"] == at_home
    assert any(space["key"] == output["displayed"]["workspace"] and owner in space["placements"]
               for space in spaces)
    return record["epoch"], record["revision"], spaces, owner["window"]


def replacement(keyboard, mouse):
    initial = idle_head(None, focused=True, ready=lambda: framed("startup"))
    _, _, solo, terminal_id = inventory(initial, layout="scroll")
    width, height = initial["width"], initial["height"]
    wide = width * 2 // 3
    neighbor = ["sh", "-ec", '''
        export WAYLAND_DEBUG=client
        exec foot --app-id=neighbor 2>"$XDG_RUNTIME_DIR/neighbor.trace"
    ''']
    reload_profile(binding(e.KEY_ENTER, neighbor))
    chord(keyboard, e.KEY_ENTER)
    adjacent = idle_head(initial["presented_frame"], focused=True, ready=lambda: framed("neighbor"))
    neighbor_id = inventory(adjacent)[-1]
    assert neighbor_id != terminal_id
    reload_profile(f'''
[[keyboard.extra_bindings]]
code = {e.KEY_Y}
modifiers = ["super"]
action = "cycle-master-width"
''')
    chord(keyboard, e.KEY_SPACE)
    # The workspace layout changes on request. Wait for the output receipt
    # before invoking an action that is only valid on the displayed layout.
    master = idle_head(adjacent["presented_frame"], focused=True,
                       ready=lambda: desktop_record()[1]["displayed"]["layout"] == "master-stack")
    entered = keyboard_enter("startup")
    chord(keyboard, e.KEY_LEFT)
    selected = idle_head(master["presented_frame"], focused=True, ready=entered)
    assert inventory(selected, layout="master-stack")[-1] == terminal_id
    chord(keyboard, e.KEY_Y)

    def tiled(name, divider=wide):
        return (framed(name, size=(divider, height)) and
                framed("neighbor", size=(width - divider, height)))

    def sides(name):
        # Cross the divider in both directions. The left target is beyond
        # halfway, so a reset to equal columns cannot satisfy both enters.
        left = (width * 7 // 12, height // 2)
        right = (width * 5 // 6, height // 2)
        aim_pointer(mouse, left, tolerance=16)
        for client, target in (("neighbor", right), (name, left)):
            path = RUNTIME / f"{client}.trace"
            trace = path.read_bytes()
            root = re.search(rb"wl_keyboard[@#]\d+\.enter\(\d+, (wl_surface[@#]\d+),", trace)[1]
            enter = re.compile(rb"wl_pointer[@#]\d+\.enter\(\d+, " + root + rb",")
            aim_pointer(mouse, target, tolerance=16)
            idle_head(None, focused=True, ready=lambda: enter.search(path.read_bytes(), len(trace)))

    try:
        before = idle_head(selected["presented_frame"], focused=True, ready=lambda: tiled("startup"))
    except TimeoutError:
        # Only synthetic numeric geometry, never the raw Wayland trace.
        for name, expected in (("startup", wide), ("neighbor", width - wide)):
            trace = (RUNTIME / f"{name}.trace").read_text()
            sizes = re.findall(r"xdg_toplevel[@#]\d+\.configure\((\d+), (\d+),", trace)
            ready = framed(name, size=(expected, height))
            print(f"desktop: {name} expects {expected}x{height}, recent offers {sizes[-4:]}, framed {ready}")
        raise
    epoch, _, original, owner = inventory(before, layout="master-stack")
    assert owner == terminal_id
    home, tail = original
    peer, = [p for p in home["placements"] if p["window"] == neighbor_id]
    assert peer["displayed"] and peer["home"] and not peer["focused"]
    sides("startup")

    def bind(command):
        reload_profile(f'''
[[keyboard.extra_bindings]]
code = {e.KEY_Y}
modifiers = ["super"]
action = "replace-terminal"
app_id = "startup"
command = {json.dumps(command)}
''')

    def unchanged(head):
        current, _, spaces, owner = inventory(head, layout="master-stack")
        assert current == epoch and spaces == original and owner == terminal_id
        sides("startup")

    def replaced(head):
        current, _, (active, empty), owner = inventory(head, layout="master-stack")
        assert current == epoch and active["key"] == home["key"] and empty == tail
        assert owner not in (terminal_id, neighbor_id) and peer in active["placements"]
        old, child = [p for p in active["placements"] if p != peer]
        assert old["window"] == terminal_id and child["window"] == owner
        assert old["home"] and child["home"] and not child.get("scratchpad")
        for name in ("controller", "displayed", "focused"):
            assert not old[name] and child[name], name
        sides("viewer")
        return owner

    bind(["/missing"])
    offset = LOG.stat().st_size
    chord(keyboard, e.KEY_Y)
    diagnostic(offset, "yambaru: launch failed:")
    unchanged(idle_head(None, focused=True, ready=lambda: tiled("startup")))

    bind(terminal("viewer", direct=True))
    chord(keyboard, e.KEY_Y)
    shown = idle_head(before["presented_frame"], focused=True, ready=lambda: tiled("viewer"))
    viewer = replaced(shown)
    # The child can outlive this binding, its output generation and the
    # active guest VT. Only the original terminal should return on close.
    reload_profile("")
    lifecycle()
    shown = idle_head(None, focused=True, ready=lambda: tiled("viewer"))
    assert replaced(shown) == viewer
    entered = keyboard_enter("startup")
    process = request_close(keyboard, "viewer", shown)
    resumed = idle_head(shown["presented_frame"], focused=True,
                        ready=lambda: not process.exists() and entered() and tiled("startup"))
    unchanged(resumed)
    print("desktop: terminal survived failed launch, viewer replug and confirmed slot return")
    print("desktop: master and neighbor kept their sizes and pointer sides", wide, width - wide, height)

    chord(keyboard, e.KEY_SPACE)
    restored = idle_head(resumed["presented_frame"], focused=True,
                         ready=lambda: tiled("startup", width // 2))
    entered = keyboard_enter("neighbor")
    chord(keyboard, e.KEY_RIGHT)
    focused = idle_head(restored["presented_frame"], focused=True, ready=entered)
    entered = keyboard_enter("startup")
    chord(keyboard, e.KEY_Q)
    assert "xdg_toplevel" in diagnostic(0, ".close()", RUNTIME / "neighbor.trace")
    again = idle_head(focused["presented_frame"], focused=True, ready=entered)
    assert inventory(again, layout="scroll")[2:] == (solo, terminal_id)


def scratch_workspace(pair, keyboard, head):
    epoch, _, spaces, owner = inventory(head)
    home, tail = spaces
    toggle_binding = f'''
[[keyboard.extra_bindings]]
code = {e.KEY_Y}
modifiers = ["super"]
action = "toggle-scratch-workspace"
'''
    launch = binding(e.KEY_D, terminal("scratch-tile"), extra=True)
    reload_profile(toggle_binding + launch)

    def toggle(focused):
        nonlocal head
        chord(keyboard, e.KEY_Y)
        head = idle_head(head["presented_frame"], focused=focused,
                         retired={identity(head["workspace"])})

    def restored():
        current, _, pages, active = inventory(head)
        assert current == epoch and active == owner
        assert identity(head["workspace"]) == identity(home["key"])
        assert pages[0]["key"] == home["key"] and pages[-1]["key"] == tail["key"]
        assert [p["window"] for p in pages[0]["placements"]] == [p["window"] for p in home["placements"]]
        for down in (True, False):
            key(keyboard, e.KEY_A, down)
            pair.wait("key", client="B", key=e.KEY_A, pressed=down)
        return pages

    toggle(False)
    unused = identity(head["workspace"])
    assert unused not in {identity(page["key"]) for page in spaces}
    toggle(True)
    assert len(restored()) == 2
    toggle(False)
    scratch = identity(head["workspace"])
    assert scratch != unused
    chord(keyboard, e.KEY_D)
    head = idle_head(head["presented_frame"], focused=True, ready=lambda: framed("scratch-tile"))
    _, _, pages, tile = inventory(head, layout="scroll")
    assert len(pages) == 3 and identity(pages[1]["key"]) == scratch and tile != owner
    toggle(True)
    assert len(restored()) == 3
    toggle(True)
    assert identity(head["workspace"]) == scratch and inventory(head)[3] == tile
    process = request_close(keyboard, "scratch-tile", head)
    head = idle_head(head["presented_frame"], focused=True, retired={scratch},
                     ready=lambda: not process.exists())
    assert len(restored()) == 2
    reload_profile("")
    print("desktop: tiled scratch workspace preserved home, tail and both keyboard owners")
    return head


def workspace_moves(pair, keyboard, head):
    extra = f'''
[[keyboard.extra_bindings]]
code = {e.KEY_Y}
modifiers = ["super"]
action = "move-to-next-workspace"
'''
    epoch, revision, spaces, moved = inventory(head)
    origin, tail = spaces
    assert not tail["placements"]
    other, = [p["window"] for p in origin["placements"] if p["window"] != moved]

    def step(target, client, *keys, split):
        nonlocal head, revision, spaces
        chord(keyboard, *keys)
        head = idle_head(head["presented_frame"], focused=True, retired={identity(head["workspace"])})
        assert identity(head["workspace"]) == identity(target)
        current, newer, spaces, owner = inventory(head)
        assert current == epoch and newer > revision
        revision = newer
        assert spaces[0]["key"] == origin["key"]
        assert owner == (moved if client == "B" else other)
        homes = [(space["key"], p["window"]) for space in spaces for p in space["placements"]
                 if p["home"]]
        assert len(homes) == 2 and (origin["key"], other) in homes
        assert (tail["key"] if split else origin["key"], moved) in homes
        for down in (True, False):
            key(keyboard, e.KEY_A, down)
            pair.wait("key", client=client, key=e.KEY_A, pressed=down)

    reload_profile(extra)
    step(tail["key"], "B", e.KEY_LEFTSHIFT, e.KEY_PAGEDOWN, split=True)
    step(origin["key"], "B", e.KEY_LEFTSHIFT, e.KEY_PAGEUP, split=False)
    print("desktop: default workspace move and return")

    # Change the extra action as well as colliding with a default. Neither
    # edit may take effect. The old empty tail may have been pruned.
    reload_profile(extra.replace("move-to-next", "move-to-previous") + f'''
[[keyboard.extra_bindings]]
code = {e.KEY_PAGEUP}
modifiers = ["super"]
action = "next-workspace"
''', valid=False)
    source, tail = spaces
    assert source["key"] == origin["key"] and not tail["placements"]
    step(tail["key"], "B", e.KEY_Y, split=True)
    step(origin["key"], "A", e.KEY_PAGEUP, split=True)
    step(tail["key"], "B", e.KEY_PAGEDOWN, split=True)
    step(origin["key"], "B", e.KEY_LEFTSHIFT, e.KEY_PAGEUP, split=False)
    reload_profile("")
    print("desktop: extra move and default navigation survived collision")
    return epoch, moved


def window_frames(pair, maximized, fullscreen, *clients, closing=False):
    # A newer ack can supersede a buffer before its callback. Drain both
    # clients after the matching frame and follow any replacement through
    # that barrier, even when only the XDG state changed.
    deadline = monotonic() + 8
    commits = {}
    # The closing sync also covers activation changes caused by typing.
    # Replay through it before waiting for any superseding commits. A
    # focus-only step can leave an already presented client unchanged.
    index = 0 if closing else len(pair.events)
    completed = set(clients) if closing else set()
    syncing = closing
    while monotonic() < deadline:
        if index == len(pair.events):
            pair.read(deadline)
        event = pair.events[index]
        index += 1
        if event["event"] == "synced":
            if index < len(pair.events):
                continue
            if len(completed) == len(clients):
                return commits
            syncing = False
            continue
        client = event["client"]
        if client not in clients:
            continue
        if event["event"] == "commit":
            commits[client] = event
            completed.discard(client)
        elif event["event"] == "frame" and client in commits:
            commit = commits[client]
            if (event["id"] == commit["id"] and
                    (commit["maximized"], commit["fullscreen"]) == (maximized, fullscreen)):
                completed.add(client)
                if not syncing and len(completed) == len(clients):
                    pair.send("sync")
                    syncing = True
    raise TimeoutError("desktop window state frame")


def window_frame(pair, maximized, fullscreen, client="B"):
    return window_frames(pair, maximized, fullscreen, client)[client]


def move_pointer(mouse, state, dx, dy):
    mouse.write(e.EV_REL, e.REL_X, dx)
    mouse.write(e.EV_REL, e.REL_Y, dy)
    mouse.syn()
    return seat(lambda s: s["motions"] > state["motions"])


def aim_pointer(mouse, target, tolerance=2):
    # Correct for libinput acceleration using the observed logical position.
    state = seat()
    for _ in range(32):
        dx, dy = (round(a - b) for a, b in zip(target, state["pointer"]))
        if max(abs(dx), abs(dy)) <= tolerance:
            return
        state = move_pointer(mouse, state, round(dx / 3), round(dy / 3))
    raise AssertionError(state)


def column_roundtrip(pair, keyboard, mouse, head, epoch, owner):
    _, _, spaces, _ = inventory(head)
    home, = [w for w in spaces if w["placements"]]
    peer, = [p["window"] for p in home["placements"] if p["window"] != owner]
    width, height = head["width"], head["height"]
    half, wide = width // 2, width * 2 // 3
    row, tall, short = height // 2, height * 2 // 3, height // 3
    cycle_height = (e.KEY_LEFTSHIFT, e.KEY_R)

    def double_click(side):
        # Start inside B, then steer by its own surface coordinates. Fitting
        # the column can move its origin even when the mouse hasn't moved.
        aim_pointer(mouse, (half, height - tall // 2), tolerance=48)
        pair.sync()
        axis, coord = {"left": (e.REL_X, "x"), "top": (e.REL_Y, "y")}[side]
        delta = -4
        for _ in range(32):
            mouse.write(e.EV_REL, axis, delta)
            mouse.syn()
            distance = pair.wait("motion", client="B")[coord]
            if 0 <= distance <= 10:
                break
            delta = round((6 - distance) / 3)
        else:
            raise AssertionError((side, distance))

        key(keyboard, e.KEY_LEFTMETA, True)
        try:
            pair.wait("key", client="B", key=e.KEY_LEFTMETA, pressed=True)
            # Fence each physical edge, including libinput's debounced up,
            # before the next press or releasing Super on the other device.
            for _ in range(2):
                key(mouse, e.BTN_RIGHT, True)
                seat(lambda s: s["buttons_down"] == 1)
                key(mouse, e.BTN_RIGHT, False)
                seat(lambda s: not s["buttons_down"])
        finally:
            key(keyboard, e.KEY_LEFTMETA, False)

    def step(action, tile_width, height_a, height_b, *, width_b=None, layout="scroll", focused="B"):
        nonlocal head
        pair.events.clear()
        if isinstance(action, tuple):
            chord(keyboard, *action)
            shortcut = action[-1]
        else:
            double_click(action)
            shortcut = None
        widths = {"A": tile_width, "B": tile_width if width_b is None else width_b}
        heights = {"A": height_a, "B": height_b}
        visible = [client for client, size in heights.items() if size is not None]
        switching = shortcut in (e.KEY_LEFT, e.KEY_RIGHT, e.KEY_UP, e.KEY_DOWN)
        if switching and len(visible) == 2:
            # Moving focus between visible tiles need not resize either app.
            # Request a callback on A only after the new owner gets focus.
            pair.wait("keyboard_enter", client=focused)
            pair.send("frame")
            pair.wait("frame", client="A", id=0)
        else:
            window_frames(pair, False, False, *visible)
            if switching and not pair.all("keyboard_enter"):
                pair.wait("keyboard_enter", client=focused)
        shown = idle_head(head["presented_frame"], focused=True)
        assert shown["generation"] == head["generation"] and shown["workspace"] == head["workspace"]
        current, _, spaces, controller = inventory(shown, layout=layout)
        assert current == epoch and controller == (peer if focused == "A" else owner)
        active, = [w for w in spaces if w["placements"]]
        assert active["key"] == home["key"] and active["layout"] == layout
        placements = active["placements"]
        assert len(placements) == 2
        for position, (client, window) in enumerate((("A", peer), ("B", owner)), 1):
            placement, = [p for p in placements if p["window"] == window]
            assert placement["home"] and placement["displayed"] == (client in visible)
            if len(visible) == 1 and client == focused:
                assert placement["tab"] == {"position": position, "count": 2}
            else:
                assert "tab" not in placement
        for down in (True, False):
            key(keyboard, e.KEY_A, down)
            pair.wait("key", client=focused, key=e.KEY_A, pressed=down)
        pair.sync()
        for client, commit in window_frames(pair, False, False, *visible, closing=True).items():
            size = (widths[client], heights[client])
            assert (commit["width"], commit["height"]) == size, (action, commit)
        if switching:
            pair.one("keyboard_enter", focused)
            pair.one("keyboard_leave", "B" if focused == "A" else "A")
        else:
            assert not pair.all("keyboard_leave")
        assert not pair.all("button")
        assert not any(ev["key"] == shortcut for ev in pair.all("key"))
        assert all(ev["client"] == focused for ev in pair.all("key") if ev["key"] == e.KEY_A)
        assert all(ev["client"] in visible for ev in pair.all("frame"))
        assert not any(ev["maximized"] or ev["fullscreen"] for ev in pair.all("commit"))
        head = shown

    step((e.KEY_LEFTBRACE,), half, row, row)
    step((e.KEY_R,), wide, row, row)
    step(cycle_height, wide, height - tall, tall)

    # A new vertical strip starts ungrouped despite the saved horizontal split.
    step((e.KEY_V,), width, row, row, layout="vertical")
    step((e.KEY_UP,), width, row, row, layout="vertical", focused="A")
    step((e.KEY_DOWN,), width, row, row, layout="vertical")
    step((e.KEY_LEFTBRACE,), half, row, row, layout="vertical")
    step((e.KEY_R,), half, tall, tall, layout="vertical")

    # Enter from a resized band so even the initial equal split resizes both apps.
    toggle = (e.KEY_B,)
    rotate = (e.KEY_LEFTSHIFT, e.KEY_B)
    cycle = (e.KEY_LEFTCTRL, e.KEY_B)
    step(toggle, half, height, height, width_b=width - half, layout="split")
    step(rotate, width, row, height - row, layout="split")
    step(cycle, width, short, height - short, layout="split")
    step(cycle, width, tall, height - tall, layout="split")
    step(cycle, width, row, height - row, layout="split")
    step((e.KEY_UP,), width, row, height - row, layout="split", focused="A")
    step(cycle, width, tall, height - tall, layout="split", focused="A")

    # Rotation keeps A's larger share. The trailing client takes the odd pixel.
    step(rotate, wide, height, height, width_b=width - wide, layout="split", focused="A")
    step((e.KEY_RIGHT,), wide, height, height, width_b=width - wide, layout="split")
    step(toggle, half, tall, tall, layout="vertical")
    step(toggle, wide, height, height, width_b=width - wide, layout="split")
    step((e.KEY_SPACE,), half, tall, tall, layout="vertical")
    print("desktop: recursive splits rotated, cycled both sides, changed focus and restored the band and homes")

    step((e.KEY_V,), wide, height - tall, tall)
    print("desktop: vertical bands changed focus, grouped and resized, then restored the horizontal split and homes")

    # Start from an asymmetric stack so entering master-stack resizes both
    # clients. Every following command must deliver both physical widths.
    reload_profile(f'''
[[keyboard.extra_bindings]]
code = {e.KEY_Y}
modifiers = ["super"]
action = "cycle-master-width"

[[keyboard.extra_bindings]]
code = {e.KEY_D}
modifiers = ["super"]
action = "toggle-deck"
''')
    for code, layout, share in (
        (e.KEY_SPACE, "master-stack", half),
        (e.KEY_Y, "master-stack", wide),
        (e.KEY_D, "deck", half),
        (e.KEY_Y, "deck", wide),
        (e.KEY_Y, "deck", width // 3),
        (e.KEY_D, "master-stack", wide),
        (e.KEY_Y, "master-stack", width // 3),
        (e.KEY_Y, "master-stack", half),
    ):
        step((code,), share, height, height, width_b=width - share, layout=layout)
    step((e.KEY_SPACE,), wide, height - tall, tall)
    reload_profile("")
    print(f"desktop: master-stack and deck kept independent widths {half}/{wide}/{width // 3}")

    # A hidden row has no frame. Restore the asymmetric height request.
    step((e.KEY_TAB,), wide, None, height)
    step((e.KEY_UP,), wide, height, None, focused="A")
    step((e.KEY_DOWN,), wide, None, height)
    step((e.KEY_TAB,), wide, height - tall, tall)
    step((e.KEY_W,), width, height - tall, tall)
    step((e.KEY_W,), wide, height - tall, tall)
    step(cycle_height, wide, height - short, short)
    step(cycle_height, wide, height - row, row)
    step(cycle_height, wide, height - tall, tall)
    step((e.KEY_LEFTCTRL, e.KEY_R), wide, row, row)

    step(cycle_height, wide, height - tall, tall)
    step("left", width, height - tall, tall)
    step("left", wide, height - tall, tall)
    step("top", wide, row, row)
    print(f"desktop: Super+secondary double-click width {wide}->{width}->{wide}, "
          f"rows {height - tall}/{tall}->{row}/{row}")

    step((e.KEY_R,), width // 3, row, row)
    step((e.KEY_R,), half, row, row)
    step((e.KEY_RIGHTBRACE,), half, height, height)
    print("desktop: tabs switched focus and typing, then restored both split frames and heights")
    print("desktop: column presets cycled, fit without expansion and restored automatic rows")
    print("desktop: stacked and separated both tiles without moving focus or home")
    return head


def cycle_monocle(pair, keyboard, head, epoch, owner, peer):
    for code, client, expected in ((e.KEY_RIGHT, "A", peer), (e.KEY_LEFT, "B", owner)):
        pair.events.clear()
        chord(keyboard, code)
        commit = window_frame(pair, False, False, client)
        assert (commit["width"], commit["height"]) == (head["width"], head["height"])
        if not pair.all("keyboard_enter"):
            pair.wait("keyboard_enter", client=client)
        pair.one("keyboard_enter", client)
        pair.one("keyboard_leave", "B" if client == "A" else "A")
        shown = idle_head(head["presented_frame"], focused=True)
        assert shown["generation"] == head["generation"] and shown["workspace"] == head["workspace"]
        current, _, spaces, controller = inventory(shown)
        assert current == epoch and controller == expected
        active, = [w for w in spaces if w["placements"]]
        assert active["layout"] == "monocle"
        assert [p["window"] for p in active["placements"] if p["displayed"]] == [expected]
        for down in (True, False):
            key(keyboard, e.KEY_A, down)
            pair.wait("key", client=client, key=e.KEY_A, pressed=down)
        pair.sync()
        assert not any(ev["key"] == code for ev in pair.all("key"))
        head = shown
    print("desktop: monocle cycled focus and full-size client frames without expansion")
    return head


def window_states(pair, keyboard, mouse, epoch, owner):
    pair.send("commits")
    pair.wait("synced")
    head = column_roundtrip(pair, keyboard, mouse, idle_head(None, focused=True), epoch, owner)
    previous = None
    toggle_float = (e.KEY_LEFTSHIFT, e.KEY_SPACE)
    simulate = (e.KEY_LEFTSHIFT, e.KEY_F)
    for codes, state, label in (
        ((e.KEY_LEFTSHIFT, e.KEY_M), "monocle", "Super+Shift+M selected the active tile"),
        ((e.KEY_SPACE,), "tiled", "Super+Space restored scrolling columns"),
        (simulate, "simulated-tile", "Super+Shift+F kept fullscreen inside a tile"),
        ((e.KEY_M,), "maximized", "Super+M maximized"),
        ((e.KEY_F,), "fullscreen", "Super+F fullscreen over maximize"),
        ((e.KEY_F,), "maximized", "Super+F restored maximize"),
        ((e.KEY_M,), "tiled", "Super+M restored tile"),
        ((e.KEY_T,), "pinned", "Super+T pinned a tile above its workspace"),
        ((e.KEY_T,), "tiled", "Super+T restored the pinned column"),
        (toggle_float, "floating", "Super+Shift+Space floated"),
        (simulate, "simulated-float", "Super+Shift+F kept fullscreen inside a float"),
        ((e.KEY_F,), "fullscreen", "Super+F fullscreen over float"),
        (simulate, "simulated-float", "Super+Shift+F contained a fullscreen app"),
        (simulate, "floating", "Super+Shift+F ended simulated fullscreen"),
        ((e.KEY_F,), "fullscreen", "Super+F fullscreen over float"),
        ((e.KEY_F,), "floating", "Super+F restored float"),
        (toggle_float, "tiled", "Super+Shift+Space retiled"),
    ):
        pair.events.clear()
        chord(keyboard, *codes)
        maximized = state == "maximized"
        fullscreen = state in ("fullscreen", "simulated-tile", "simulated-float")
        commit = window_frame(pair, maximized, fullscreen)
        if previous:
            assert commit["serial"] != previous["serial"] and commit["id"] > previous["id"]
        previous = commit
        # Only real expansion and monocle remove the other tile.
        single = state in ("maximized", "fullscreen", "monocle")
        width = head["width"] if single else head["width"] // 2
        floating = state in ("floating", "simulated-float", "pinned")
        height = head["height"] * 3 // 4 if floating else head["height"]
        assert (commit["width"], commit["height"]) == (width, height), (state, commit)
        shown = idle_head(head["presented_frame"], focused=True)
        assert shown["generation"] == head["generation"] and shown["workspace"] == head["workspace"]
        current, _, spaces, controller = inventory(shown)
        assert current == epoch and controller == owner
        placements = [p for space in spaces for p in space["placements"]]
        other, = [p for p in placements if p["window"] != owner]
        assert other["displayed"] == (not single)
        pinned = [p["window"] for p in placements if p.get("always_on_top")]
        assert pinned == ([owner] if state == "pinned" else [])

        if state == "floating":
            _, colors = capture(keyboard, e.KEY_LEFTCTRL, (width, height))
            assert colors == ((0, 0), (0, 0), (0, 0)), colors
            print("desktop: focused screenshot matched the floating client")
        if state == "fullscreen":
            # None may leave fullscreen or change its restore target.
            chord(keyboard, e.KEY_M)
            chord(keyboard, *toggle_float)
            chord(keyboard, e.KEY_T)
        for down in (True, False):
            key(keyboard, e.KEY_A, down)
            pair.wait("key", client="B", key=e.KEY_A, pressed=down)
        pair.sync()
        assert not pair.all("keyboard_leave")
        assert not any(ev["key"] in (e.KEY_M, e.KEY_F, e.KEY_SPACE, e.KEY_P, e.KEY_T)
                       for ev in pair.all("key"))
        for event in pair.all("commit"):
            if event["client"] == "A":
                assert not event["maximized"] and not event["fullscreen"]
            elif event["seq"] > commit["seq"]:
                assert (event["maximized"], event["fullscreen"]) == (maximized, fullscreen)
        head = shown
        print("desktop:", label)
        if state == "monocle":
            head = cycle_monocle(pair, keyboard, head, epoch, owner, other["window"])
    return head


def sticky_roundtrip(pair, keyboard, head, epoch, owner):
    _, revision, spaces, focused = inventory(head)
    home, tail = spaces
    assert focused == owner and not tail["placements"]
    pair.events.clear()
    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_T)
    # Membership alone need not repaint the active tiles. Round-trip the
    # keyboard release, then request a callback on the adjacent client.
    pair.wait("key", client="B", key=e.KEY_LEFTMETA, pressed=False)
    pair.send("frame")
    pair.wait("frame", client="A", id=0)
    current, newer, spaces, focused = inventory(head)
    assert current == epoch and newer > revision and focused == owner
    assert [w["key"] for w in spaces] == [home["key"], tail["key"]]
    original, copy = [p for w in spaces for p in w["placements"] if p.get("sticky")]
    assert original["window"] == copy["window"] == owner
    assert original["home"] and not copy["home"] and not copy["displayed"]
    assert not any(ev["key"] == e.KEY_T for ev in pair.all("key"))

    pair.sync()
    pair.events.clear()
    chord(keyboard, e.KEY_PAGEDOWN)
    commit = window_frame(pair, False, False)
    assert (commit["width"], commit["height"]) == (head["width"] // 2, head["height"] * 3 // 4)
    shown = idle_head(head["presented_frame"], focused=True, retired={identity(home["key"])})
    assert identity(shown["workspace"]) == identity(tail["key"])
    current, _, spaces, focused = inventory(shown, at_home=False)
    assert current == epoch and focused == owner
    copy, = spaces[1]["placements"]
    assert copy["sticky"] and copy["controller"] and not copy["home"]
    for down in (True, False):
        key(keyboard, e.KEY_A, down)
        pair.wait("key", client="B", key=e.KEY_A, pressed=down)

    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_T)
    empty = idle_head(shown["presented_frame"], focused=False)
    assert empty["workspace"] == shown["workspace"]
    pair.sync()
    pair.events.clear()
    chord(keyboard, e.KEY_PAGEUP)
    commit = window_frame(pair, False, False)
    assert (commit["width"], commit["height"]) == (head["width"] // 2, head["height"])
    restored = idle_head(empty["presented_frame"], focused=True, retired={identity(tail["key"])})
    current, _, spaces, focused = inventory(restored)
    assert current == epoch and focused == owner
    assert spaces[0]["key"] == home["key"] and spaces[1] == tail
    assert all(p["home"] and not p.get("sticky") for p in spaces[0]["placements"])
    print("desktop: sticky copy followed the workspace switch without moving home")
    return restored


def switch_windows(pair, keyboard, head):
    original = seat()["focus"]
    assert original is not None
    pair.sync()

    def frame():
        # Fence the observed input with a new surface callback. An older
        # submission can still flip after the seat processes the chord.
        pair.send("frame")
        pair.wait("frame", client="A", id=0)

    for action, source, target in (
        ("held", "B", "A"),
        ("quick", "A", "B"),
        ("escape", "B", "B"),
        ("reset", "B", "B"),
    ):
        pair.events.clear()
        key(keyboard, e.KEY_LEFTALT, True)
        key(keyboard, e.KEY_TAB, True)
        # On the return trip release both keys without waiting for a flip.
        if action != "quick":
            seat(lambda s: s["keys_down"] == 2)
            frame()
            preview = snapshot(lambda n: presented(n, head["presented_frame"]))
            assert preview["seat"]["focus"] == original
            shown = single_head(preview)
            assert shown["generation"] == head["generation"] and shown["workspace"] == head["workspace"]
            head = shown
            pair.sync()
            assert not pair.all("keyboard_leave") and not pair.all("keyboard_enter")

        if action != "held":
            key(keyboard, e.KEY_TAB, False)
        if action == "escape":
            key(keyboard, e.KEY_ESC, True)
            key(keyboard, e.KEY_ESC, False)
        if action == "reset":
            # An all-up kernel reset is not a physical Alt release.
            keyboard.write(e.EV_KEY, e.KEY_LEFTALT, 0)
            keyboard.write(e.EV_SYN, e.SYN_REPORT, 1)
        else:
            key(keyboard, e.KEY_LEFTALT, False)

        if source != target:
            pair.wait("keyboard_enter", client=target)
            if action == "held":
                # Neither the enter payload nor the later up may leak Tab.
                key(keyboard, e.KEY_TAB, False)
        else:
            pair.wait("key", client=source, key=e.KEY_LEFTALT, pressed=False)
            snapshot(lambda n: not n["seat"]["keys_down"] and n["keyboard"]["settled"])
            frame()

        state = snapshot(lambda n: presented(n, head["presented_frame"]) and
                         not n["seat"]["keys_down"] and n["keyboard"]["settled"])
        idle(state["seat"])
        focus = state["seat"]["focus"]
        assert focus is not None and (focus == original) == (target == "B")
        shown = single_head(state)
        assert shown["generation"] == head["generation"] and shown["workspace"] == head["workspace"]
        head = shown
        pair.sync()
        assert not pair.all("enter_key")
        keys = pair.all("key")
        assert [(ev["client"], ev["key"], ev["pressed"]) for ev in keys] == [
            (source, e.KEY_LEFTALT, True), (source, e.KEY_LEFTALT, False),
        ]
        if source != target:
            assert keys[-1]["seq"] < pair.one("keyboard_leave", source)["seq"]
            pair.one("keyboard_enter", target)
        else:
            assert not pair.all("keyboard_leave") and not pair.all("keyboard_enter")
    print("desktop: Alt+Tab switched both ways; Escape and input reset kept focus")
    return head


def shortcut_help(pair, keyboard, head):
    original = seat()["focus"]
    assert original is not None
    expected = dict(head["workspace"], mode="help")
    pair.sync()
    pair.events.clear()

    def open_help(after, code):
        chord(keyboard, code)
        pair.wait("key", client="B", key=e.KEY_LEFTMETA, pressed=False)
        shown, live = receipt(after, "help")
        assert shown["generation"] == head["generation"] and shown["workspace"] == expected
        assert live["focus"] == original
        return shown["presented_frame"]

    def private(record):
        text = json.dumps(record).lower()
        assert "jade" not in text and "lantern" not in text

    reload_profile(f'''
[[keyboard.extra_bindings]]
code = {e.KEY_Y}
modifiers = ["super"]
action = "shortcut-help"
label = "Jade lantern"
''')
    try:
        opened = open_help(head["presented_frame"], e.KEY_F1)
        for code in (e.KEY_J, e.KEY_A, e.KEY_D, e.KEY_E):
            key(keyboard, code, True)
            key(keyboard, code, False)
        # Correct a typo. Two held keys distinguish this edit from any of
        # the earlier taps. Require a repaint before asking A for a fence.
        key(keyboard, e.KEY_X, True)
        key(keyboard, e.KEY_BACKSPACE, True)
        snapshot(lambda n: presented(n, opened) and n["seat"]["keys_down"] == 2)
        key(keyboard, e.KEY_BACKSPACE, False)
        key(keyboard, e.KEY_X, False)
        idle(seat(lambda s: not s["keys_down"]))
        pair.send("frame")
        pair.wait("frame", client="A", id=0)
        state = snapshot()
        shown = single_head(state)
        assert shown["generation"] == head["generation"] and shown["workspace"] == expected
        assert state["seat"]["focus"] == original
        private(state)
        private(json.loads(check_output(["yam", "desktop"], timeout=3, **pilot())))

        key(keyboard, e.KEY_ESC, True)
        restored, held = receipt(shown["presented_frame"], key_held=True)
        key(keyboard, e.KEY_ESC, False)
        assert restored["workspace"] == head["workspace"] and held["focus"] == original
        for down in (True, False):
            key(keyboard, e.KEY_F, down)
            pair.wait("key", client="B", key=e.KEY_F, pressed=down)
        reopened = open_help(restored["presented_frame"], e.KEY_Y)
    finally:
        reload_profile("")

    restored, live = receipt(reopened)
    assert restored["generation"] == head["generation"] and restored["workspace"] == head["workspace"]
    assert live["focus"] == original
    pair.sync()
    private(pair.events)
    assert not pair.all("enter_key") and not pair.all("keyboard_leave")
    assert [(ev["client"], ev["key"], ev["pressed"]) for ev in pair.all("key")] == [
        ("B", code, down) for code in (e.KEY_LEFTMETA, e.KEY_F, e.KEY_LEFTMETA)
        for down in (True, False)
    ]
    print("desktop: shortcut help kept search private, restored typing and closed on reload")
    return restored


def named_modes(pair, keyboard, head):
    original = seat()["focus"]
    assert original is not None
    pair.sync()
    pair.events.clear()

    def private(record):
        text = json.dumps(record).lower()
        for token in ("ambermap", "tealmap", "coral", "indigo", "super+d", '"g"', '"f6"'):
            assert token not in text

    def visible(after, mode):
        state = snapshot(lambda n: presented(n, after) and not n["seat"]["keys_down"] and
                         single_head(n)["workspace"]["mode"] == mode)
        shown = single_head(state)
        assert shown["generation"] == head["generation"]
        assert shown["workspace"] == dict(head["workspace"], mode=mode)
        idle(state["seat"])
        assert state["seat"]["focus"] == original
        private(state)
        if mode == "key-mode":
            private(json.loads(check_output(["yam", "desktop"], timeout=3, **pilot())))
        return shown

    reload_profile(f'''
[[keyboard.extra_bindings]]
code = {e.KEY_D}
modifiers = ["super"]
action = "enter-mode"
name = "AmberMap"

[[keyboard.modes.AmberMap]]
code = {e.KEY_G}
action = "enter-mode"
name = "TealMap"
label = "Coral branch"

[[keyboard.modes.TealMap]]
symbol = "F6"
action = "toggle-maximized"
label = "Indigo tile"
''')
    try:
        shown = head
        for cancel in (True, False):
            chord(keyboard, e.KEY_D)
            pair.wait("key", client="B", key=e.KEY_LEFTMETA, pressed=False)
            shown = visible(shown["presented_frame"], "key-mode")

            # Both lists have the same public mode. Fence the observed G
            # press with a new callback so a late first-list flip cannot win.
            key(keyboard, e.KEY_G, True)
            try:
                seat(lambda s: s["keys_down"] == 1)
            finally:
                key(keyboard, e.KEY_G, False)
            pair.send("frame")
            pair.wait("frame", client="A", id=0)
            shown = visible(shown["presented_frame"], "key-mode")

            code = e.KEY_ESC if cancel else e.KEY_F6
            key(keyboard, code, True)
            try:
                if not cancel:
                    commit = window_frame(pair, True, False)
                    assert (commit["width"], commit["height"]) == (head["width"], head["height"])
            finally:
                key(keyboard, code, False)
            shown = visible(shown["presented_frame"], "idle")
            for down in (True, False):
                key(keyboard, e.KEY_A, down)
                pair.wait("key", client="B", key=e.KEY_A, pressed=down)
            if cancel:
                pair.sync()
                assert not any(ev["maximized"] for ev in pair.all("commit"))

        chord(keyboard, e.KEY_M)
        restored = window_frame(pair, False, False)
        assert (restored["width"], restored["height"]) == (head["width"] // 2, head["height"])
        shown = visible(shown["presented_frame"], "idle")
    finally:
        reload_profile("")

    pair.sync()
    private(pair.events)
    assert not pair.all("enter_key") and not pair.all("keyboard_leave")
    assert [(ev["client"], ev["key"], ev["pressed"]) for ev in pair.all("key")] == [
        ("B", code, down) for code in (e.KEY_LEFTMETA, e.KEY_A, e.KEY_LEFTMETA, e.KEY_A, e.KEY_LEFTMETA)
        for down in (True, False)
    ]
    print("desktop: named modes cancelled privately, maximized B and restored its tile")
    return shown


def overview_corner(pair, keyboard, mouse, head):
    # Only A can request a fresh frame from the pair, so make it the game.
    def focus(code, client):
        pair.events.clear()
        chord(keyboard, code)
        pair.wait("keyboard_enter", client=client)
        pair.send("frame")
        pair.wait("frame", client="A", id=0)
        return idle_head(None, focused=True)

    def enter():
        before = seat()
        assert max(before["pointer"]) >= 3
        start = monotonic()
        edge = move_pointer(mouse, before, -4000, -4000)
        assert edge["pointer"] == [0, 0], edge
        return start

    def stays_idle():
        # Fence the far side of a full dwell with a new visible client frame.
        until = monotonic() + 0.4
        while True:
            last = monotonic() >= until
            pair.send("frame")
            pair.wait("frame", client="A", id=0)
            state = snapshot()
            assert single_head(state)["workspace"] == head["workspace"], state
            assert state["seat"]["focus"] == owner and state["seat"]["pointer"] == [0, 0]
            if last:
                return

    origin = seat()["pointer"]
    reload_profile(f'\n[desktop.overview_corners]\n"{head["connector"]}" = ["top-left"]\n')
    try:
        head = focus(e.KEY_LEFT, "A")
        owner = seat()["focus"]
        started = enter()
        shown, live = receipt(head["presented_frame"], "overview", number=1)
        assert monotonic() - started >= 0.3
        assert live["focus"] == owner and live["pointer"] == [0, 0]
        key(keyboard, e.KEY_ESC, True)
        restored, held = receipt(shown["presented_frame"], key_held=True)
        key(keyboard, e.KEY_ESC, False)
        assert restored["workspace"] == head["workspace"] and held["focus"] == owner
        released = seat(lambda s: not s["keys_down"])
        move_pointer(mouse, released, -24, -24)
        stays_idle()

        inside = move_pointer(mouse, seat(), 24, 24)
        assert min(inside["pointer"]) >= 3, inside
        chord(keyboard, e.KEY_F)
        game = window_frame(pair, False, True, "A")
        assert (game["width"], game["height"]) == (head["width"], head["height"])
        idle_head(restored["presented_frame"], focused=True)
        enter()
        stays_idle()
        chord(keyboard, e.KEY_F)
        window_frame(pair, False, False, "A")
        head = focus(e.KEY_RIGHT, "B")
    finally:
        reload_profile("")
        aim_pointer(mouse, origin)
    print("desktop: overview corner opened once and stayed off in fullscreen")
    return head


def picker_frame(pair):
    # A higher frame number can still belong to an earlier submission.
    # Commit a callback after the seat processed the input and wait for
    # that exact surface commit to present, without replacing its buffer.
    pair.send("frame")
    pair.wait("frame", client="A", id=0)
    idle_head(None, focused=True)


def picker(pair, keyboard, mouse, head):
    center_y(mouse)
    before = aim(mouse)
    pair.sync()
    pair.events.clear()

    def open_picker():
        chord(keyboard, e.KEY_P)
        pair.wait("pointer_leave", client="A")
        picker_frame(pair)

    def tap(code):
        key(keyboard, code, True)
        key(keyboard, code, False)

    paths = set(RUNTIME.glob("yambaru-sdr-*.png"))
    open_picker()
    tap(e.KEY_ESC)
    pair.wait("pointer_enter", client="A")
    assert set(RUNTIME.glob("yambaru-sdr-*.png")) == paths
    open_picker()
    offset = LOG.stat().st_size
    key(keyboard, e.KEY_C, True)
    seat(lambda s: s["keys_down"] == 1)
    key(keyboard, e.KEY_C, False)
    picker_frame(pair)
    tap(e.KEY_ENTER)
    path, colors = saved(offset, (head["width"], head["height"]))
    assert all(high == 255 for _, high in colors), colors
    paths.add(path)
    pair.wait("pointer_enter", client="A")

    open_picker()
    offset = LOG.stat().st_size
    key(mouse, e.BTN_LEFT, True)
    held = seat(lambda s: s["buttons_down"] == 1)
    assert not held["grabbed"] and held["pointer"] == before["pointer"]
    mouse.write(e.EV_REL, e.REL_X, 28)
    mouse.write(e.EV_REL, e.REL_Y, 20)
    mouse.syn()
    end = seat(lambda s: s["motions"] > held["motions"])
    size = tuple(int(b + 0.5) - int(a + 0.5) + 1
                 for a, b in zip(held["pointer"], end["pointer"]))
    assert min(size) > 2
    key(mouse, e.BTN_LEFT, False)
    path, colors = saved(offset, size)
    assert all(high < 255 for _, high in colors), colors
    paths.add(path)
    assert set(RUNTIME.glob("yambaru-sdr-*.png")) == paths
    pair.wait("pointer_enter", client="A")
    for down in (True, False):
        key(keyboard, e.KEY_A, down)
        pair.wait("key", client="B", key=e.KEY_A, pressed=down)
    pair.sync()
    assert not pair.all("button") and not pair.all("keyboard_leave")
    assert not any(event["key"] in (e.KEY_P, e.KEY_ESC, e.KEY_C, e.KEY_ENTER)
                   for event in pair.all("key"))
    print("desktop: picker cancelled, included cursor and cropped a private region without client input")


def window_picker(pair, keyboard, mouse, head):
    # The screenshot picker left the pointer over A and the keyboard on B.
    before = seat()
    record = json.loads(check_output(["yam", "desktop"], timeout=3, **pilot()))
    output, = record["state"]["outputs"]
    workspace = output["displayed"]["workspace"]
    assert output["connector"] == head["connector"] and identity(workspace) == identity(head["workspace"])
    active, = [ws for ws in output["workspaces"] if ws["key"] == workspace]
    target, = [p for p in active["placements"] if p["displayed"] and not p["focused"]]
    assert target["controller"]
    command = ["yam", "pick-window"]
    files = set(RUNTIME.iterdir())
    pair.events.clear()

    @contextmanager
    def prompt():
        with Popen(command, stdout=PIPE, stderr=PIPE, **pilot()) as request:
            try:
                pair.wait("pointer_leave", client="A")
                picker_frame(pair)
                yield request
            finally:
                if request.poll() is None:
                    request.kill()
        pair.wait("pointer_enter", client="A")
        restored = seat(lambda s: not s["keys_down"])
        idle(restored)
        assert restored["focus"] == before["focus"] and restored["pointer"] == before["pointer"]

    def click():
        key(mouse, e.BTN_LEFT, True)
        held = seat(lambda s: s["buttons_down"] == 1)
        assert not held["grabbed"] and held["focus"] == before["focus"]
        key(mouse, e.BTN_LEFT, False)
        idle(seat(lambda s: not s["buttons_down"]))
        picker_frame(pair)

    def check(status, data, **fields):
        assert status == (1 if "error" in fields else 0)
        assert data.endswith(b"\n") and data.count(b"\n") == 1
        assert json.loads(data) == {"version": 1, "id": 1, **fields}

    def finish(request, code, **fields):
        key(keyboard, code, True)
        try:
            data, err = request.communicate(timeout=3)
        finally:
            key(keyboard, code, False)
        check(request.returncode, data, **fields)
        assert "error" in fields or not err

    # Enabling window identity queries never opts in to pixel disclosure.
    denied = run(["yam", "pick-color"], capture_output=True, timeout=3, **pilot())
    check(denied.returncode, denied.stdout, type="error", error="unavailable")
    with prompt() as request:
        # Neither screenshot controls nor the click alone may release an ID.
        for code in (e.KEY_C, e.KEY_ENTER):
            key(keyboard, code, True)
            seat(lambda s: s["keys_down"] == 1)
            key(keyboard, code, False)
            idle(seat(lambda s: not s["keys_down"]))
        click()
        busy = run(command, capture_output=True, timeout=3, **pilot())
        check(busy.returncode, busy.stdout, type="error", error="busy")
        finish(request, e.KEY_ESC, type="error", error="cancelled")

    with prompt() as request:
        request.kill()
        assert request.communicate(timeout=3) == (b"", b"") and request.returncode < 0

    with prompt() as request:
        click()
        finish(request, e.KEY_ENTER, type="picked-window", epoch=record["epoch"],
               output=output["key"], workspace=workspace, window=target["window"])

    for down in (True, False):
        key(keyboard, e.KEY_A, down)
        pair.wait("key", client="B", key=e.KEY_A, pressed=down)
    pair.sync()
    assert not pair.all("button") and not pair.all("keyboard_leave")
    assert not pair.all("keyboard_enter") and not pair.all("enter_key")
    assert [(ev["client"], ev["key"], ev["pressed"]) for ev in pair.all("key")] == [
        ("B", e.KEY_A, True), ("B", e.KEY_A, False),
    ]
    assert set(RUNTIME.iterdir()) == files
    print("desktop: window picker cancelled, recovered after disconnect and shared only A's ID")


def shortcuts(keyboard, mouse, frame):
    # Replaced defaults and the fixture's F12 must reach an ordinary
    # focused application. Wait for actual key edges, not a quiet interval.
    reload_profile("[keyboard]\nbindings = []\n")
    with clients(devices=True) as pair:
        assert not any(event["available"] for event in pair.all("input_method_manager"))
        head = idle_head(frame, focused=True)
        for code in (e.KEY_ENTER, e.KEY_F1):
            chord(keyboard, code)
            for down in (True, False):
                pair.wait("key", client="B", key=code, pressed=down)
        for down in (True, False):
            key(keyboard, e.KEY_F12, down)
            pair.wait("key", client="B", key=e.KEY_F12, pressed=down)
        head = scratch_workspace(pair, keyboard, head)
        epoch, owner = workspace_moves(pair, keyboard, head)
        head = window_states(pair, keyboard, mouse, epoch, owner)
        head = sticky_roundtrip(pair, keyboard, head, epoch, owner)
        head = switch_windows(pair, keyboard, head)
        head = shortcut_help(pair, keyboard, head)
        head = named_modes(pair, keyboard, head)
        head = overview_corner(pair, keyboard, mouse, head)
        picker(pair, keyboard, mouse, head)
        window_picker(pair, keyboard, mouse, head)
    empty_tail(head)

    # The invalid second command must not publish the first one. A failed
    # exec on a separate binding must leave the accepted launch operational.
    reload_profile(binding(e.KEY_F, terminal("bound")) + binding(e.KEY_G, ["/missing"]))
    reload_profile(binding(e.KEY_F, FORBIDDEN) + binding(e.KEY_G, []), valid=False)
    offset = LOG.stat().st_size
    chord(keyboard, e.KEY_G)
    print(diagnostic(offset, "yambaru: launch failed:"))
    frame = desktop(None, focused=False)
    chord(keyboard, e.KEY_F)
    desktop(frame, focused=True, ready=lambda: framed("bound"))
    reload_profile("")
    return close_terminal(keyboard, "bound")


def quit_with_terminal(keyboard, frame):
    # No guest-installed foot, wrapper, explicit command or fixture env here.
    chord(keyboard, e.KEY_ENTER)
    shown = desktop(frame, focused=True)
    children = (Path("/proc") / PID.read_text() / "task").glob("*/children")
    child, = [pid for path in children for pid in path.read_text().split()]
    process = Path("/proc") / child
    assert process.stat().st_uid == 1000 and "foot" in (process / "exe").readlink().name
    # A printable key must produce another flip while the terminal owns
    # focus. Leave the partial line unsubmitted and the client still live.
    for down in (True, False):
        key(keyboard, e.KEY_A, down)
    typed = desktop(shown, focused=True)
    assert process.exists()
    print("default foot focused", child, shown, typed)
    offset = LOG.stat().st_size
    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_Q)
    print(diagnostic(offset, "desktop: clean exit"))


def clipboard_access():
    idle_head(None, focused=True, ready=MANAGER.is_file)
    private = MANAGER.read_text()
    public = check_output(["wayland-info"], text=True, timeout=5, **pilot())
    assert "wl_seat" in private and "wl_seat" in public
    assert "ext_data_control_manager_v1" in private and "ext_data_control_manager_v1" not in public
    for interface in ("zwlr_layer_shell_v1", "ext_workspace_manager_v1",
                      "ext_session_lock_manager_v1", "ext_image_copy_capture_manager_v1"):
        assert interface not in private
    offset = LOG.stat().st_size
    reload_profile("clipboard_manager = []\n", valid=False)
    assert "requires restart" in diagnostic(offset, "changing desktop.clipboard_manager")
    reload_profile("")
    print("desktop: private clipboard grant isolated and immutable on reload")


def main():
    with devices(keys=KEYS) as (keyboard, mouse), open_pad() as pad:
        start(export=False)
        head = idle_head(None, focused=True)
        assert head["signal"]["requested"] == "hdr"
        assert head["signal"]["fallback_reason"] == "edid"
        print("desktop: HDR request settled on verified SDR without an EDID")
        clipboard_access()
        screenshots(keyboard)
        minimize(keyboard)
        scratchpad(keyboard)
        named_scratchpad(keyboard)
        replacement(keyboard, mouse)
        close_terminal(keyboard, "startup")
        origin = idle_head(None, focused=False)
        destination = exercise(keyboard, mouse, pad, origin)
        blank = empty_tail(destination, origin)
        quit_with_terminal(keyboard, shortcuts(keyboard, mouse, blank))


if __name__ == "__main__":
    if sys.argv[1:2] == ["--login"]:
        login(sys.argv[2:])
    else:
        main()
