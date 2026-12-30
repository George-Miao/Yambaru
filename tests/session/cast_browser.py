"""Share two public windows, one at a time, in the offline Firefox VKMS guest."""

from configparser import ConfigParser
from contextlib import redirect_stdout
import json
import os
from pathlib import Path
import re
import resource
import signal
from subprocess import DEVNULL, PIPE, Popen
import sys
from time import monotonic, sleep
import traceback
import tty

from evdev import ecodes as e

from cast import BUS, shown
from desktop import KEYS, chord, desktop
from lock import inventory, press, wait_for
from login import CONFIG, INSTALLED, check_environment, publish_pid
from native import devices, key
from pad import open_pad
from session import DISPLAY, RUNTIME, start, vkms_port


ROOT = RUNTIME / "cast-browser"
TRACE = ROOT / "status"
PAGE = INSTALLED / "share.html"
SCRIPT = [sys.executable, __file__]
COLORS = {"first": "ff00ff", "second": "00ff00"}


def require_guest():
    if not (__debug__ and Path(__file__).resolve().is_relative_to("/nix/store") and
            (INSTALLED / "cast-browser-guest").samefile(__file__) and
            PAGE.resolve(strict=True).is_relative_to("/nix/store") and
            "yambaru.cast-browser=1" in Path("/proc/cmdline").read_text().split() and
            Path("/run/start-yambaru").is_fifo() and
            (RUNTIME / "tty-session").stat().st_uid == 1000 and vkms_port().is_file() and
            not any(Path("/sys/class/net").glob("*/device"))):
        raise SystemExit("requires the disposable browser cast guest")
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def terminal(name):
    return ["foot", f"--app-id=cast-{name}", f"--override=colors-dark.background={COLORS[name]}",
            "--", *SCRIPT, "--tile", name]


def login(connector):
    assert os.getuid() == os.geteuid() == 1000 and os.ttyname(0) == "/dev/tty1"
    entry = ConfigParser(interpolation=None)
    entry.read(INSTALLED / "yambaru.desktop")
    command = entry["Desktop Entry"]["Exec"]
    assert Path(command).is_absolute()
    settings = (RUNTIME / "output.toml").read_text()
    assert connector in settings
    settings += f'''
[[keyboard.extra_bindings]]
code = {e.KEY_Y}
modifiers = ["super"]
action = "spawn"
command = {json.dumps(terminal("second"))}
[[keyboard.extra_bindings]]
code = {e.KEY_I}
modifiers = ["super"]
action = "spawn"
command = {json.dumps([*SCRIPT, "--browser"])}
[[keyboard.extra_bindings]]
code = 31
modifiers = ["super", "ctrl", "shift"]
action = "switch-sharing"
[[keyboard.extra_bindings]]
code = {e.KEY_T}
modifiers = ["super", "ctrl"]
action = "toggle-window-tag"
name = "Project.A"
[[keyboard.extra_bindings]]
code = {e.KEY_T}
modifiers = ["super", "ctrl", "shift"]
action = "toggle-workspace-subscription"
name = "Project.A"
[scene.window]
inactive_dim = 0
motion.reduced = true
[desktop]
screencast = true
autostart = {json.dumps([terminal("first")])}
'''
    profile = ROOT / CONFIG
    profile.parent.mkdir(parents=True)
    profile.write_text(settings)
    publish_pid(os.getpid())
    os.execve(command, [command], dict(os.environ, XDG_CONFIG_HOME=str(ROOT),
                                      DBUS_SESSION_BUS_ADDRESS=BUS))


def tile(name):
    assert os.ttyname(0).startswith("/dev/pts/")
    tty.setraw(0)

    def fill(color):
        os.write(1, f"\033[?25l\033]11;#{color}\033\\\033[49m\033[2J".encode())

    fill(COLORS[name])
    path = ROOT / name
    os.mkfifo(path, 0o600)
    with path.open("rb", buffering=0) as control:
        assert control.read(1) == b"+"
        fill("ff0000")
        path.with_suffix(".painted").touch()
    signal.pause()


def browser():
    profile = ROOT / "profile"
    profile.mkdir(mode=0o700)
    (profile / "user.js").write_text('''
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("browser.startup.page", 0);
user_pref("browser.aboutwelcome.enabled", false);
user_pref("browser.newtabpage.enabled", false);
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("network.captive-portal-service.enabled", false);
user_pref("network.connectivity-service.enabled", false);
''')
    # Filter the disposable client's protocol stream in memory. Never record
    # raw titles, portal traffic, stderr or even an unrecognized page status.
    title = re.compile(rb'xdg_toplevel[@#]\d+\.set_title\("Yambaru share '
                       rb'(ready|request|first|black|second|revoked|quiet|denied|failed)\b')
    env = dict(os.environ, MOZ_ENABLE_WAYLAND="1", WAYLAND_DEBUG="client")
    command = ["firefox", "-profile", str(profile), PAGE.as_uri()]
    with TRACE.open("xb", buffering=0) as trace, Popen(
            command, env=env, stdin=DEVNULL, stdout=DEVNULL, stderr=PIPE) as process:
        for line in process.stderr:
            if match := title.search(line):
                trace.write(match[1] + b"\n")
        trace.write(b"failed\n")


def status():
    words = TRACE.read_bytes().splitlines() if TRACE.exists() else []
    for error in (b"denied", b"failed"):
        if error in words:
            print(error.decode(), file=sys.__stdout__, flush=True)
            raise AssertionError(error)
    return words


def expect(word, *, timeout=10):
    deadline = monotonic() + timeout
    while monotonic() < deadline:
        if word in status():
            print(word.decode(), file=sys.__stdout__, flush=True)
            return
        sleep(0.02)
    raise TimeoutError(word)


def alt(keyboard, code):
    key(keyboard, e.KEY_LEFTALT, True)
    press(keyboard, code)
    key(keyboard, e.KEY_LEFTALT, False)


def allow_firefox(keyboard, clients):
    # This Firefox build paints its permission panel inside the existing
    # toplevel. Wait out its activation delay without disabling the guard
    # or granting a stored permission. Alt+A is the en-US Allow shortcut.
    frame = desktop(None, focused=True)
    press(keyboard, e.KEY_G)
    expect(b"request")
    enabled = monotonic() + 2
    desktop(frame, focused=True)
    wait_for(lambda: monotonic() >= enabled and shown(3) == clients)
    assert b"first" not in status()
    alt(keyboard, e.KEY_A)


def approve(keyboard, clients, previous=None):
    windows, browser = clients

    def chooser():
        view = shown(len(windows) + 1, dialog=True)
        if view and view[1] not in windows and view[1] != previous:
            assert all(window in view[0] for window in windows)
            return view[1]

    dialog = wait_for(chooser)
    frame = desktop(None, focused=True)
    if previous is not None:
        expect(b"black")
        assert chooser() == dialog
    # Mixed chooser: monitor, first, second, Firefox. Switching stays in
    # window mode: first, second, Firefox. Neither chooser has a default.
    alt(keyboard, e.KEY_2)
    desktop(frame, focused=True)
    assert chooser() == dialog
    assert (b"first" if previous is None else b"second") not in status()
    alt(keyboard, e.KEY_S)
    assert wait_for(lambda: shown(len(windows))) == (windows, browser)
    return dialog


def repaint(keyboard, clients):
    # Challenge the stopped receiver with a new, forbidden color on both
    # still-visible roots. Fence the writes on the actual desktop, not a
    # timer in the page, before starting its quiet observation interval.
    for name in COLORS:
        path = ROOT / name
        frame = desktop(None, focused=True)
        with os.fdopen(os.open(path, os.O_WRONLY | os.O_NONBLOCK), "wb", buffering=0) as control:
            control.write(b"+")
        desktop(frame, focused=True, ready=path.with_suffix(".painted").exists)
    assert shown(3) == clients
    press(keyboard, e.KEY_V)
    expect(b"quiet")


def tagged(window, subscribed):
    output, = inventory()["state"]["outputs"]
    view = output["displayed"]
    if not view or view["overview"]:
        return False
    space, = [w for w in output["workspaces"] if w["key"] == view["workspace"]]
    if space["subscriptions"] != (["Project.A"] if subscribed else []):
        return False
    tagged = [p for p in space["placements"] if p["tags"]]
    return (len(tagged) == 1 and tagged[0]["tags"] == ["Project.A"] and
            tagged[0]["window"] == window and tagged[0]["home"] and tagged[0]["controller"])


def main(keyboard):
    wait_for((RUNTIME / "bus").is_socket)
    start(export=False)
    check_environment()
    frame = desktop(None, focused=True, ready=(ROOT / "first").is_fifo)
    chord(keyboard, e.KEY_SPACE)
    desktop(frame, focused=True)
    first, owner = wait_for(lambda: shown(1))
    # Adding a subscription to a window's home cannot duplicate the tile;
    # removing it must preserve the separately assigned tag and home.
    chord(keyboard, e.KEY_LEFTCTRL, e.KEY_T)
    wait_for(lambda: tagged(owner, False))
    for subscribed in (True, False):
        chord(keyboard, e.KEY_LEFTCTRL, e.KEY_LEFTSHIFT, e.KEY_T)
        wait_for(lambda: tagged(owner, subscribed))
    frame = desktop(None, focused=True)
    chord(keyboard, e.KEY_Y)
    desktop(frame, focused=True, ready=(ROOT / "second").is_fifo)
    pair, second = wait_for(lambda: shown(2))
    assert pair == [*first, second] and second not in first
    frame = desktop(None, focused=True)
    chord(keyboard, e.KEY_I)
    expect(b"ready", timeout=25)
    desktop(frame, focused=True)
    clients = wait_for(lambda: shown(3))
    windows, browser = clients
    assert windows == [*pair, browser] and browser not in pair

    allow_firefox(keyboard, clients)
    dialog = approve(keyboard, clients)
    expect(b"first")
    assert b"black" not in status() and tagged(owner, False)
    chord(keyboard, e.KEY_LEFTCTRL, e.KEY_LEFTSHIFT, e.KEY_S)
    approve(keyboard, clients, dialog)
    expect(b"second")
    assert b"revoked" not in status() and tagged(owner, False)
    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_S)
    expect(b"revoked")
    repaint(keyboard, clients)


def failure(kind, error, tb):
    # Shared desktop helpers can attach a whole snapshot to an exception.
    # Report only call sites, even on startup and timeout failures.
    for frame, line in traceback.walk_tb(tb):
        print(frame.f_code.co_name, line, file=sys.stderr)


if __name__ == "__main__":
    sys.excepthook = failure
    require_guest()
    args = sys.argv[1:]
    if len(args) == 2 and args[0] == "--login":
        login(args[1])
    elif not args and os.getuid() == os.geteuid() == 0:
        with redirect_stdout(None), devices(keys=KEYS) as (keyboard, _), open_pad():
            main(keyboard)
    else:
        assert os.getuid() == os.geteuid() == 1000 and os.environ["WAYLAND_DISPLAY"] == DISPLAY
        assert "DISPLAY" not in os.environ and "WAYLAND_SOCKET" not in os.environ
        if args == ["--browser"]:
            browser()
        elif len(args) == 2 and args[0] == "--tile" and args[1] in COLORS:
            tile(args[1])
        else:
            raise SystemExit("invalid browser cast guest invocation")
