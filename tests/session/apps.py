"""Copy between real Wayland clients in the disposable NixOS login guest."""

from configparser import ConfigParser
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
from select import select
import signal
from subprocess import PIPE, Popen
import sys
from time import monotonic, sleep
import tomllib
import tty

from evdev import ecodes as e

from desktop import KEYS, binding, chord, desktop, empty_tail, framed, idle_head
from login import CONFIG, INSTALLED, check_environment, launch
from native import devices, key
from navigation import identity
from pad import open_pad
from session import DISPLAY, LOG, RUNTIME, diagnostic, pilot, start


SCRIPT = [sys.executable, __file__]
PASTE = RUNTIME / "paste"
FIREFOX = RUNTIME / "firefox.trace"
READER = RUNTIME / "reader.trace"


def reader():
    # No shell or line discipline. Advertise readiness through foot only after
    # enabling bracketed paste. Keep the pty open until the user closes foot.
    assert os.getuid() == 1000 and os.isatty(0)
    signal.alarm(30)
    PASTE.with_suffix(".pid").write_text(str(os.getpid()))
    tty.setraw(0)
    os.write(1, b"\033[?2004h\033]2;Paste ready\007")
    data = bytearray()
    while not data.endswith(b"\033[201~"):
        chunk = os.read(0, 256 - len(data))
        assert chunk, "missing or oversized paste"
        data.extend(chunk)
    temporary = PASTE.with_suffix(".new")
    temporary.write_bytes(data)
    temporary.rename(PASTE)
    signal.pause()


def client(name):
    assert os.getuid() == 1000 and os.environ["WAYLAND_DISPLAY"] == DISPLAY
    assert "DISPLAY" not in os.environ and "WAYLAND_SOCKET" not in os.environ
    if name == "firefox":
        profile = RUNTIME / "browser-profile"
        profile.mkdir(mode=0o700)
        (profile / "user.js").write_text('''
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("browser.startup.page", 0);
user_pref("browser.aboutwelcome.enabled", false);
user_pref("browser.newtabpage.enabled", false);
user_pref("browser.tabs.warnOnClose", false);
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("network.captive-portal-service.enabled", false);
user_pref("network.connectivity-service.enabled", false);
''')
        os.environ["MOZ_ENABLE_WAYLAND"] = "1"
        command = ["firefox", "-profile", str(profile), (INSTALLED / "selection.html").as_uri()]
    else:
        assert name == "reader"
        command = ["foot", "--app-id=reader", "--", *SCRIPT, "--read"]
    # Launches detach stdio. Trace only the two disposable clients; public
    # status intentionally includes neither titles nor application IDs.
    (RUNTIME / f"{name}.pid").write_text(str(os.getpid()))
    with (RUNTIME / f"{name}.trace").open("xb") as trace:
        os.dup2(trace.fileno(), 2)
    os.environ["WAYLAND_DEBUG"] = "client"
    os.execvp(command[0], command)


def login(connector):
    assert os.getuid() == 1000 and os.ttyname(0) == "/dev/tty1"
    entry = ConfigParser(interpolation=None)
    entry.read(INSTALLED / "yambaru.desktop")
    root = RUNTIME / "settings"
    config = root / CONFIG
    config.parent.mkdir(parents=True)
    settings = (RUNTIME / "output.toml").read_text()
    assert connector in settings
    settings += binding(e.KEY_F, [*SCRIPT, "--client", "firefox"])
    settings += binding(e.KEY_ENTER, [*SCRIPT, "--client", "reader"])
    for code, action in [(e.KEY_PAGEDOWN, "next-workspace"), (e.KEY_PAGEUP, "previous-workspace"),
                         (e.KEY_Q, "close"), (e.KEY_Q, "quit")]:
        mods = ["super", "shift"] if action == "quit" else ["super"]
        settings += f'''
[[keyboard.bindings]]
code = {code}
modifiers = {json.dumps(mods)}
action = "{action}"
'''
    config.write_text(settings)
    launch([entry["Desktop Entry"]["Exec"]], dict(os.environ, XDG_CONFIG_HOME=str(root)))


@contextmanager
def feed(*args):
    with Popen(["yam", *args], stdout=PIPE, **pilot()) as process:
        try:
            yield lines(process.stdout.fileno())
            assert process.wait(timeout=5) == 0, args
        finally:
            if process.poll() is None:
                process.kill()


def lines(fd):
    pending = b""
    while True:
        while b"\n" not in pending:
            if not select([fd], [], [], 8)[0]:
                raise TimeoutError("yam stream")
            chunk = os.read(fd, 4096)
            if not chunk:
                assert not pending, pending
                return
            pending += chunk
        line, _, pending = pending.partition(b"\n")
        event = json.loads(line)
        print("yam", event)
        yield event


class Status:
    def __init__(self, watch, bar, connector):
        self.watch = watch
        self.bar = bar
        self.connector = connector
        self.epoch = None
        self.revision = -1

    def shown(self, number, *, focused, retired=None):
        deadline = monotonic() + 8
        for event in self.watch:
            assert monotonic() < deadline and event["type"] == "desktop", event
            assert self.epoch is None or self.epoch == event["epoch"]
            assert event["revision"] > self.revision
            self.epoch, self.revision = event["epoch"], event["revision"]
            state = event["state"]
            if not state["outputs"]:
                continue
            head, = state["outputs"]
            assert head["connector"] == self.connector
            if retired and any(w["key"] == retired for w in head["workspaces"]):
                continue
            view = head["displayed"]
            if not view or len(head["workspaces"]) < number:
                continue
            workspace = head["workspaces"][number - 1]
            if workspace["key"] != view["workspace"] or view["overview"]:
                continue
            visible = [p for p in workspace["placements"] if p["displayed"]]
            if len(visible) != int(focused):
                continue
            if focused:
                owner, = visible
                if not (owner["focused"] and owner["controller"]):
                    continue
                assert state["keyboard"] == head["key"]
            break
        else:
            raise EOFError("yam desktop disconnected")

        for line in self.bar:
            assert monotonic() < deadline, line
            fields = line["tooltip"].split(" · ")
            if (line["text"] == f"{number} {view['layout']}" and
                    f"Output: {self.connector}" in fields and
                    f"Placements: {int(focused)}" in fields and
                    ("Focused" in fields) == focused):
                if focused:
                    assert f"Keyboard: {self.connector}" in fields
                break
        else:
            raise EOFError("yam waybar disconnected")
        return workspace["key"], owner["window"] if focused else None


def trace_event(path, pattern, offset=0, timeout=8):
    deadline = monotonic() + timeout
    while not path.exists():
        if monotonic() >= deadline:
            raise TimeoutError(path)
        sleep(0.02)
    with path.open("rb") as stream:
        stream.seek(offset)
        pending = b""
        while monotonic() < deadline:
            line = stream.readline()
            if not line.endswith(b"\n"):
                pending += line
                sleep(0.01)
                continue
            if re.search(pattern, pending + line):
                print(path.name, pending + line)
                return
            pending = b""
    raise TimeoutError((path, pattern))


def ctrl(keyboard, *codes):
    keys = (e.KEY_LEFTCTRL, *codes)
    for code in keys:
        key(keyboard, code, True)
    for code in reversed(keys):
        key(keyboard, code, False)


def running(path):
    process = Path("/proc") / path.with_suffix(".pid").read_text()
    assert process.stat().st_uid == 1000
    return process


def close(keyboard, path):
    offset = path.stat().st_size
    chord(keyboard, e.KEY_Q)
    trace_event(path, rb"xdg_toplevel[@#]\d+\.close\(\)", offset)


def workflow(keyboard, status, frame):
    first, _ = status.shown(1, focused=False)
    chord(keyboard, e.KEY_F)
    trace_event(FIREFOX, rb'xdg_toplevel[@#]\d+\.set_title\(".*Yambaru clipboard ready', timeout=25)
    trace_event(FIREFOX, rb"wl_keyboard[@#]\d+\.enter\(")
    firefox = running(FIREFOX)
    print("apps: guest pid firefox", firefox.name, flush=True)
    frame = desktop(frame, focused=True)
    browser = status.shown(1, focused=True)
    assert browser[0] == first
    # A newer frame can still belong to page loading. Require the focused
    # Firefox field to report the whole selection before asking it to copy.
    offset = FIREFOX.stat().st_size
    ctrl(keyboard, e.KEY_A)
    trace_event(FIREFOX, rb'xdg_toplevel[@#]\d+\.set_title\(".*Yambaru selection complete', offset)
    frame = desktop(frame, focused=True)
    offset = FIREFOX.stat().st_size
    ctrl(keyboard, e.KEY_C)
    trace_event(FIREFOX, rb"wl_data_device[@#]\d+\.set_selection\(wl_data_source", offset)

    chord(keyboard, e.KEY_PAGEDOWN)
    frame = desktop(frame, focused=False)
    second, _ = status.shown(2, focused=False)
    assert second != first
    chord(keyboard, e.KEY_ENTER)
    trace_event(READER, rb'xdg_toplevel[@#]\d+\.set_title\("Paste ready"')
    trace_event(READER, rb"wl_data_device[@#]\d+\.selection\(wl_data_offer")
    frame = desktop(frame, focused=True, ready=lambda: framed("reader"))
    terminal = status.shown(2, focused=True)
    assert terminal[0] == second and terminal[1] != browser[1]
    foot = running(READER)
    print("apps: guest pid foot", foot.name, flush=True)
    sink = running(PASTE)
    print("apps: guest pid reader", sink.name, flush=True)
    assert not PASTE.exists()
    source = FIREFOX.stat().st_size
    offset = READER.stat().st_size
    ctrl(keyboard, e.KEY_LEFTSHIFT, e.KEY_V)
    trace_event(READER, rb'wl_data_offer[@#]\d+\.receive\(', offset)
    trace_event(FIREFOX, rb'wl_data_source[@#]\d+\.send\(', source)
    frame = desktop(None, focused=True, ready=PASTE.exists)
    assert PASTE.read_bytes() == "\033[200~Yambaru: Firefox → foot\033[201~".encode()
    print("apps: exact UTF-8 bracketed paste")

    offset = FIREFOX.stat().st_size
    chord(keyboard, e.KEY_PAGEUP)
    trace_event(FIREFOX, rb"wl_keyboard[@#]\d+\.enter\(", offset)
    home = idle_head(frame, focused=True, retired={identity(second)})
    assert identity(home["workspace"]) == identity(first)
    assert status.shown(1, focused=True) == browser
    chord(keyboard, e.KEY_PAGEDOWN)
    away = idle_head(home["presented_frame"], focused=True, retired={identity(first)})
    assert identity(away["workspace"]) == identity(second)
    assert status.shown(2, focused=True) == terminal

    # Lost focus can precede workspace retirement by a flip. Require the
    # original Firefox home after foot closes, then a fresh presented tail.
    offset = FIREFOX.stat().st_size
    close(keyboard, READER)
    restored = idle_head(away["presented_frame"], focused=True, retired={identity(second)},
                         ready=lambda: not foot.exists() and not sink.exists())
    assert identity(restored["workspace"]) == identity(first)
    trace_event(FIREFOX, rb"wl_keyboard[@#]\d+\.enter\(", offset)
    assert status.shown(1, focused=True, retired=second) == browser
    close(keyboard, FIREFOX)
    empty_tail(restored, ready=lambda: not firefox.exists())
    status.shown(1, focused=False, retired=first)
    offset = LOG.stat().st_size
    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_Q)
    print(diagnostic(offset, "desktop: clean exit"))
    final = None
    for final in status.bar:
        pass
    assert final == {"text": "", "tooltip": "", "class": ""}


def main():
    keys = {e.EV_KEY: [*KEYS[e.EV_KEY], e.KEY_PAGEUP, e.KEY_PAGEDOWN]}
    with devices(keys=keys) as (keyboard, _), open_pad():
        frame = start(export=False)
        check_environment()
        connector, = tomllib.loads((RUNTIME / "output.toml").read_text())["outputs"]
        with feed("desktop", "--watch") as watch, feed("waybar", "--output", connector) as bar:
            workflow(keyboard, Status(watch, bar, connector), frame)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--login"]:
        login(sys.argv[2])
    elif sys.argv[1:2] == ["--client"]:
        client(sys.argv[2])
    elif sys.argv[1:] == ["--read"]:
        reader()
    else:
        main()
