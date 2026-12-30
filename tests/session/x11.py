"""Exercise on-demand rootless X11 in the offline VKMS login guest only."""

from configparser import ConfigParser
from contextlib import ExitStack, redirect_stdout
import json
import os
from pathlib import Path
import re
import resource
from select import select
import signal
import stat
from subprocess import DEVNULL, PIPE, Popen, run
import sys
from time import monotonic
import tty

from evdev import ecodes as e

from apps import ctrl, running
from desktop import KEYS, PID, binding, capture, chord, idle_head, startup
from lock import Status, Stream, covered, inventory, press, wait_for
from login import CONFIG, INSTALLED, launch, publish_pid
from native import devices
from navigation import identity
from pad import open_pad
from session import DISPLAY, LOG, RUNTIME, diagnostic, pilot, start, vkms_port


SCRIPT = [sys.executable, __file__]
ROOT = RUNTIME / "x11-test"
SOCKETS = Path("/tmp/.X11-unix")
PROFILE = ROOT / CONFIG
SATELLITE = ("xwayland-satellite", ".xwayland-satellite-wrapped")


def require_guest():
    if not (__debug__ and Path(__file__).resolve().is_relative_to("/nix/store") and
            (INSTALLED / "x11-guest").samefile(__file__) and
            "yambaru.x11-test=1" in Path("/proc/cmdline").read_text().split() and
            Path("/run/start-yambaru").is_fifo() and
            (RUNTIME / "tty-session").stat().st_uid == 1000 and vkms_port().is_file()):
        raise SystemExit("requires the disposable X11 guest")
    directory = SOCKETS.lstat()
    assert directory.st_uid == 0 and directory.st_mode == stat.S_IFDIR | 0o1777
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


# A stock Tk entry, not an X connection probe. Check its actual contents on
# release. Report only completed checks, never key events or clipboard contents.
WIDGET = r'''
if {[tk windowingsystem] ne "x11"} {exit 1}
set name [lindex $argv 0]
proc mark {event} {close [open "$::name.$event" w]}
entry .input -insertofftime 0
if {$name eq "first"} {
    if {[winfo name .] ne "xentry" || [winfo class .] ne "Xentry"} {exit 1}
    .input configure -background magenta
} elseif {$name eq "second"} {
    .input configure -background cyan
}
pack .input -fill both -expand 1
bind .input <FocusIn> {
    mark focused
    if {$::name eq "first" && [.input get] eq "abcd"} {after idle offered}
}
bind .input <KeyRelease-c> {
    if {[.input get] ne "abc"} {exit 1}
    clipboard clear
    clipboard append -type {text/plain;charset=utf-8} -- [.input get]
    mark copied
}
bind .input <KeyRelease-d> {
    if {[.input get] ne "abcd"} {exit 1}
    mark typed
}
# The second paste must go through Tk's class binding. Wait for X11 to
# lose ownership of its original selection before accepting the chord.
proc offered {} {
    if {[selection own -selection CLIPBOARD] ne "" ||
            [catch {clipboard get -type UTF8_STRING} text]} {after 20 offered; return}
    if {$text ne "xyz"} {exit 1}
    mark offered
}
if {$name eq "first"} {
    # The toplevel bind tag follows Entry, even if fetching the selection
    # dispatched a nested event loop before insertion finished.
    bind . <<Paste>> {
        if {[.input get] ne "abcdxyz"} {exit 1}
        mark pasted
    }
}

# A real X11 override-redirect menu and Tk's native keyboard grab. Escape,
# Down and Return must use the class bindings, not a test key handler.
menu .actions -tearoff 0 -background red -activebackground red
.actions add command -label Ignore -command {exit 1}
.actions add command -label Choose -command {set ::chosen 1}
set popup 0
set chosen 0
set escaped 0
proc opened {} {
    set x [expr {[winfo rootx .actions] + 8}]
    set y [expr {[winfo rooty .actions] + 8}]
    if {![winfo ismapped .actions] || [winfo containing $x $y] ne ".actions" ||
            [grab current .input] ne ".actions"} {exit 1}
    foreach axis {x y} extent {width height} {
        set offset [expr {[winfo root$axis .actions] - [winfo root$axis .input]}]
        if {$offset < 0 || $offset + [winfo $extent .actions] > [winfo $extent .input]} {exit 1}
    }
    mark menu$::popup
}
proc dismissed {} {
    if {[winfo ismapped .actions] || [grab current .input] ne "" ||
            $::escaped != ($::popup == 1) || $::chosen != ($::popup == 2)} {exit 1}
    mark dismissed$::popup
}
bind .actions <KeyPress-Escape> {set ::escaped 1}
bind .actions <Unmap> {after idle dismissed}
bind .input <KeyRelease-F2> {
    incr ::popup
    set ::escaped 0
    if {$::popup == 2} {.actions configure -background blue -activebackground blue}
    set x [expr {[winfo rootx .input] + 16}]
    set y [expr {[winfo rooty .input] + 16}]
    tk_popup .actions $x $y 0
    .actions activate 0
    after idle opened
}

wm protocol . WM_DELETE_WINDOW {mark closed; destroy .}
focus .input

# After the controller's locked input, round-trip through the X server and
# drain pending events before reporting that the live widget stayed unchanged.
proc inspect {} {
    if {![file exists inspect]} {after 20 inspect; return}
    winfo atom _YAMBARU_GUEST_CHECKPOINT
    after idle {if {[.input get] eq "abcd"} {mark unchanged}}
}
if {$name eq "locked"} {inspect}
'''


def login(connector):
    assert os.getuid() == 1000 and os.ttyname(0) == "/dev/tty1"
    entry = ConfigParser(interpolation=None)
    entry.read(INSTALLED / "yambaru.desktop")
    command = [entry["Desktop Entry"]["Exec"]]
    assert Path(command[0]).is_absolute()
    env = dict(os.environ, XDG_CONFIG_HOME=str(ROOT))
    base = (RUNTIME / "output.toml").read_text() + "scale = 1.5\n"
    assert connector in base
    PROFILE.parent.mkdir(parents=True)
    (ROOT / "entry.tcl").write_text(WIDGET)
    settings = base + startup([*SCRIPT, "--client", "native"]) + "xwayland = true\n"
    settings += binding(e.KEY_F, [*SCRIPT, "--client", "first"])
    settings += binding(e.KEY_G, [*SCRIPT, "--client", "second"])
    for code, action in ((e.KEY_PAGEDOWN, "next-workspace"), (e.KEY_PAGEUP, "previous-workspace"),
                         (e.KEY_P, "screenshot-output"), (e.KEY_Q, "close"), (e.KEY_Q, "quit")):
        modifiers = ["super", "shift"] if action in ("screenshot-output", "quit") else ["super"]
        settings += f'''
[[keyboard.bindings]]
code = {code}
modifiers = {json.dumps(modifiers)}
action = "{action}"
'''
    # Tk's instance differs from its WM_CLASS class by case. Only the latter
    # should protect this window, including the pixels already on screen.
    PROFILE.write_text(settings + '\n[scene]\nprivate_apps = ["xentry"]\n')
    settings += '\n[scene]\nprivate_apps = ["Xentry"]\n'
    PROFILE.with_suffix(".private").write_text(settings)
    PROFILE.with_suffix(".off").write_text(settings.replace("xwayland = true", "xwayland = false"))
    launch(command, env)

    # The normal shutdown and its cleanup have their own proof. Leave the
    # second login locked when the disposable machine is destroyed.
    with open("/run/start-yambaru") as gate:
        assert gate.readline().strip() == connector
    PROFILE.write_text(base + startup([*SCRIPT, "--client", "locked"]) + "xwayland = true\n")
    publish_pid(os.getpid())
    os.execve(command[0], command, env)


def reader():
    assert os.getuid() == 1000 and os.ttyname(0).startswith("/dev/pts/")
    signal.alarm(60)
    tty.setraw(0)
    os.write(1, b"\033[?2004h")
    (ROOT / "ready").touch()
    for expected, event in ((b"n", "native"), (b"\033[200~abc\033[201~", "pasted"),
                            (b"r", "restored"), (b"z", "last")):
        for byte in expected:
            if os.read(0, 1) != bytes([byte]):
                raise SystemExit(1)
        if event == "pasted":
            # OSC 52 asks the focused Wayland terminal, not a separate
            # clipboard process, to offer the synthetic reply (xyz).
            os.write(1, b"\033]52;c;eHl6\033\\")
        os.write(1, b".")
        (ROOT / event).touch()
    signal.pause()


def client(name):
    assert os.getuid() == 1000 and os.environ["WAYLAND_DISPLAY"] == DISPLAY
    assert "WAYLAND_SOCKET" not in os.environ
    display = os.environ["DISPLAY"]
    assert re.fullmatch(r":[0-9]+", display)
    number = display[1:]
    authority = Path(os.environ["XAUTHORITY"])
    assert authority.parent == RUNTIME
    paths = (SOCKETS / f"X{number}", Path(f"/tmp/.X{number}-lock"), authority)
    socket, lock, auth = metadata = [path.lstat() for path in paths]
    assert all(node.st_uid == 1000 for node in metadata)
    assert stat.S_ISSOCK(socket.st_mode) and stat.S_ISREG(lock.st_mode)
    assert auth.st_mode == stat.S_IFREG | 0o600
    # Compare file identities only, never copy the display name or auth data.
    identities = json.dumps([(node.st_dev, node.st_ino) for node in metadata])
    endpoint = ROOT / "endpoint"
    if name == "native":
        endpoint.write_text(identities)
        # Consume the disposable terminal's diagnostics privately. Wait for a
        # real offer before pasting, without retaining or printing any trace.
        with Popen(["foot", "--", *SCRIPT, "--reader"], stderr=PIPE,
                   env=dict(os.environ, WAYLAND_DEBUG="client")) as foot:
            for line in foot.stderr:
                if re.search(rb"wl_data_device[@#]\d+\.selection\(wl_data_offer", line):
                    (ROOT / "offer").touch()
                elif re.search(rb"wl_data_device[@#]\d+\.set_selection\(wl_data_source", line):
                    (ROOT / "reply").touch()
        wait_for(lambda: not any(os.path.lexists(path) for path in paths))
        (ROOT / "released").touch()
    else:
        if name != "locked":
            assert endpoint.read_text() == identities
        os.chdir(ROOT)
        Path(f"{name}.pid").write_text(str(os.getpid()))
        options = ["-name", "xentry"] if name == "first" else []
        os.execvp("wish", ["wish", "entry.tcl", *options, name])


def child(parent, names):
    matches = []
    for path in (parent / "task").glob("*/children"):
        try:
            pids = path.read_text().split()
        except FileNotFoundError:
            continue  # A launcher worker exited.
        for pid in pids:
            process = Path("/proc") / pid
            try:
                exe = (process / "exe").readlink()
            except FileNotFoundError:
                continue
            if exe.name in names:
                assert exe.is_relative_to("/nix/store") and process.stat().st_uid == 1000
                assert f"PPid:\t{parent.name}" in (process / "status").read_text().splitlines()
                matches.append(process)
    assert len(matches) <= 1
    return matches[0] if matches else None


def satellite():
    return child(Path("/proc") / PID.read_text(), SATELLITE)


def reload_profile(*, fault):
    # Run as pilot, not as the uinput controller. Pin the two processes before
    # signaling; never match by argv or signal a process group.
    assert os.getuid() == 1000
    daemon = Path("/proc") / PID.read_text()
    bridge = satellite()
    assert bridge
    with ExitStack() as handles:
        owner = os.pidfd_open(int(daemon.name))
        handles.callback(os.close, owner)
        peer = os.pidfd_open(int(bridge.name))
        handles.callback(os.close, peer)
        assert satellite() == bridge and daemon.stat().st_uid == 1000
        offset = LOG.stat().st_size
        PROFILE.with_suffix(".off" if fault else ".private").replace(PROFILE)
        signal.pidfd_send_signal(owner, signal.SIGHUP)
        diagnostic(offset, "changing desktop.xwayland requires restart" if fault
                   else "yambaru: config reload accepted")
        assert satellite() == bridge
        if fault:
            signal.pidfd_send_signal(peer, signal.SIGKILL)
            assert select([peer], [], [], 5)[0]


def as_pilot(action):
    options = pilot()
    options["env"]["PYTHONPATH"] = os.environ["PYTHONPATH"]
    run([*SCRIPT, action], timeout=12, check=True, **options)


def screenshot(keyboard, head, *, color=None):
    from PIL import Image

    width, height = head["width"], head["height"]
    path, extrema = capture(keyboard, e.KEY_LEFTSHIFT, (width, height))
    try:
        if color is None:
            assert extrema == ((13, 13), (18, 18), (23, 23))
        else:
            # Inside the sole tile, away from its border, caret and text.
            with Image.open(path) as image:
                assert image.getpixel((width // 3, height // 3))[:3] == color
    finally:
        path.unlink()


def shown(after, marker, *, retired=()):
    head = idle_head(after, focused=True, ready=(ROOT / marker).exists, retired=retired)
    state = inventory()["state"]
    output, = state["outputs"]
    assert state["keyboard"] == output["key"] and not output["displayed"]["overview"]
    workspace, = [w for w in output["workspaces"] if w["key"] == output["displayed"]["workspace"]]
    assert identity(workspace["key"]) == identity(head["workspace"])
    owner, = [p for p in workspace["placements"] if p["displayed"]]
    assert owner["focused"] and owner["controller"]
    return head, owner["window"]


def scanout():
    # Observe only this guest's VKMS head. Normal captures deliberately omit
    # popups. Compare live checksums, never export pixels or log their values.
    minor = vkms_port().parent.parent.name.removeprefix("card")
    assert minor.isdecimal()
    crc = Path("/sys/kernel/debug/dri") / minor / "crtc-0/crc"
    (crc / "control").write_text("auto\n")
    # Open after the confirmed flip. Closing data stops the VKMS sampler.
    with (crc / "data").open("rb", buffering=0) as data:
        previous = None
        deadline = monotonic() + 3
        while (remaining := deadline - monotonic()) > 0 and select([data], [], [], remaining)[0]:
            sample = data.read(128).split()[1:]  # discard vblank number
            assert sample
            if previous == sample:
                return sample
            previous = sample
        raise TimeoutError("no stable VKMS scanout")


def widget(keyboard, name, after):
    focus = ROOT / f"{name}.focused"
    head, window = shown(after, focus.name)
    process = running(focus)
    bridge = satellite()
    assert bridge
    server = child(bridge, ("Xwayland", ".Xwayland-wrapped"))
    assert server
    if name != "locked":
        # Only the popup paint differs between attempts. A focus or grab
        # change alone therefore cannot pass for a menu above its parent.
        entry = scanout()
        previous = None
        for attempt in (1, 2):
            press(keyboard, e.KEY_F2)
            menu, current = shown(head["presented_frame"], f"{name}.menu{attempt}")
            assert current == window
            popup = scanout()
            assert popup != entry and popup != previous
            previous = popup
            if attempt == 1:
                press(keyboard, e.KEY_ESC)
            else:
                press(keyboard, e.KEY_DOWN)
                press(keyboard, e.KEY_ENTER)
            head, current = shown(menu["presented_frame"], f"{name}.dismissed{attempt}")
            assert current == window
            assert scanout() == entry
        if name == "first":
            screenshot(keyboard, head, color=(255, 0, 255))
            as_pilot("--protect")
            # No client redraw or focus round trip before the first mask.
            screenshot(keyboard, head)
        else:
            # The same rule must not blanket-mask the replacement client.
            screenshot(keyboard, head, color=(0, 255, 255))
        head, current = shown(None, focus.name)
        assert current == window
    for code in (e.KEY_A, e.KEY_B, e.KEY_C):
        press(keyboard, code)
    wait_for((ROOT / f"{name}.copied").exists)
    press(keyboard, e.KEY_D)
    typed, current = shown(head["presented_frame"], f"{name}.typed")
    assert current == window
    return typed, window, process, bridge, server


def tail(keyboard, home):
    chord(keyboard, e.KEY_PAGEDOWN)
    return idle_head(home["presented_frame"], focused=False, retired={identity(home["workspace"])})


def workflow(keyboard):
    start(export=False, scale=1.5)
    home, terminal = shown(None, "ready")
    press(keyboard, e.KEY_N)
    home, current = shown(home["presented_frame"], "native")
    assert current == terminal and satellite() is None
    empty = tail(keyboard, home)
    assert satellite() is None
    chord(keyboard, e.KEY_F)
    away, first, app, bridge, server = widget(keyboard, "first", empty["presented_frame"])
    assert first != terminal
    chord(keyboard, e.KEY_PAGEUP)
    home, current = shown(away["presented_frame"], "offer", retired={identity(away["workspace"])})
    assert current == terminal
    ctrl(keyboard, e.KEY_LEFTSHIFT, e.KEY_V)
    home, current = shown(home["presented_frame"], "pasted")
    assert current == terminal
    wait_for((ROOT / "reply").exists)
    chord(keyboard, e.KEY_PAGEDOWN)
    away, current = shown(home["presented_frame"], "first.offered", retired={identity(home["workspace"])})
    assert current == first
    ctrl(keyboard, e.KEY_V)
    away, current = shown(away["presented_frame"], "first.pasted")
    assert current == first
    screenshot(keyboard, away)
    chord(keyboard, e.KEY_PAGEUP)
    home, current = shown(away["presented_frame"], "reply", retired={identity(away["workspace"])})
    assert current == terminal

    # Lose a live X window. Its server and placement must disappear without
    # taking the original native application or its keyboard focus with them.
    as_pilot("--fault")
    wait_for(lambda: not any(p.exists() for p in (app, bridge, server)))
    retired = identity(away["workspace"])
    wait_for(lambda: all(identity(w["key"]) != retired
                         for w in inventory()["state"]["outputs"][0]["workspaces"]))
    press(keyboard, e.KEY_R)
    home, current = shown(home["presented_frame"], "restored")
    assert current == terminal and satellite() is None
    empty = tail(keyboard, home)
    chord(keyboard, e.KEY_G)
    # Allow the supervisor's backoff separately from the new client's map.
    wait_for(satellite)
    away, second, app, replacement, xwayland = widget(keyboard, "second", empty["presented_frame"])
    assert second not in (first, terminal) and replacement != bridge and xwayland != server
    chord(keyboard, e.KEY_Q)
    wait_for(lambda: (ROOT / "second.closed").exists() and not app.exists())
    home, current = shown(away["presented_frame"], "pasted", retired={identity(away["workspace"])})
    assert current == terminal
    press(keyboard, e.KEY_Z)
    _, current = shown(home["presented_frame"], "last")
    assert current == terminal and satellite() == replacement
    offset = LOG.stat().st_size
    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_Q)
    diagnostic(offset, "desktop: clean exit")
    wait_for(lambda: (ROOT / "released").exists() and not replacement.exists() and not xwayland.exists())


def lock_phase(keyboard):
    start(export=False, scale=1.5)
    _, _, app, bridge, server = widget(keyboard, "locked", None)
    # Unlike the PAM guest, this login stays locked. Stop only our observers
    # instead of waiting for the daemon to shut down and close their streams.
    with ExitStack() as observers:
        def observe(*args):
            process = observers.enter_context(Popen(["yam", *args], stdout=PIPE,
                                                    stderr=DEVNULL, **pilot()))
            observers.callback(process.kill)
            return Stream(process)

        status = Status(observe("desktop", "--watch"), observe("waybar"))
        status.shown(inventory())
        chord(keyboard, e.KEY_L)
        status.hide()
        covered(status)
        press(keyboard, e.KEY_D)
        covered(status)
        run(["touch", ROOT / "inspect"], check=True, timeout=3, **pilot())
        wait_for((ROOT / "locked.unchanged").exists)
        covered(status)
        assert app.exists() and satellite() == bridge and server.exists()


if __name__ == "__main__":
    require_guest()
    args = sys.argv[1:]
    if len(args) == 2 and args[0] == "--login":
        login(args[1])
    elif len(args) == 2 and args[0] == "--client" and args[1] in ("native", "first", "second", "locked"):
        client(args[1])
    elif args == ["--reader"]:
        reader()
    elif args in (["--protect"], ["--fault"]):
        reload_profile(fault=args == ["--fault"])
    elif not args and os.getuid() == os.geteuid() == 0:
        with devices(keys=KEYS) as (keyboard, _), open_pad():
            with redirect_stdout(None):
                workflow(keyboard)
            print("X11: visible menus, Escape, activation, focus, capture privacy, clipboard both ways, restart, close and shutdown")
            with redirect_stdout(None):
                lock_phase(keyboard)
            print("X11: locked inventory hidden and live entry unchanged")
    else:
        raise SystemExit("invalid X11 guest invocation")
