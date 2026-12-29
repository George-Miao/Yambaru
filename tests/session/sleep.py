"""Real logind lock and delay-inhibitor evidence, never a sleep request."""

from configparser import ConfigParser
from contextlib import redirect_stdout
from errno import ENXIO
import json
import os
from pathlib import Path
import resource
from subprocess import Popen, check_output, run
import sys

from evdev import ecodes as e

from desktop import KEYS, startup
from lock import crtc_active, inventory, locker, native, standby, wait_for
from login import CONFIG, INSTALLED, check_environment, publish_pid
from native import devices
from pad import open_pad
from session import RUNTIME, single_head, start, vkms_port


GATE = Path("/run/start-yambaru")
SESSION = RUNTIME / "tty-session"
YAM = INSTALLED / "yam"
SWAYIDLE = INSTALLED / "swayidle"
ROOT = RUNTIME / "sleep-test"
HOOK = ROOT / "hook.json"
DIRECT = ROOT / "direct.json"


def require_guest():
    if not (__debug__ and Path(__file__).resolve().is_relative_to("/nix/store") and
            (INSTALLED / "sleep-guest").samefile(__file__) and
            "yambaru.sleep-test=1" in Path("/proc/cmdline").read_text().split() and
            GATE.is_fifo() and SESSION.stat().st_uid == 1000 and vkms_port().is_file()):
        raise SystemExit("requires the disposable logind guest")
    for command in (YAM, SWAYIDLE):
        assert command.resolve(strict=True).is_relative_to("/nix/store")
        assert command.stat().st_uid == 0 and os.access(command, os.X_OK)
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def manager(method, *args):
    data = check_output(["busctl", "--system", "--json=short", "call",
                         "org.freedesktop.login1", "/org/freedesktop/login1",
                         "org.freedesktop.login1.Manager", method, *args], timeout=3)
    value, = json.loads(data)["data"]
    return value


class Inhibitor:
    def __init__(self, daemon, session):
        self.daemon = daemon
        self.session = session
        self.saw_delay = False
        self.pending = "listing"

    def owner(self):
        self.pending = "early-exit"
        assert self.daemon.poll() is None
        self.pending = "listing"
        rows = manager("ListInhibitors")
        self.pending = "owner" if self.saw_delay else "delay"
        # Match login1's actual inhibitor owner, not an unrelated system delay
        # or a similarly named command from another session.
        for what, _, _, mode, uid, pid in rows:
            if uid != 1000 or mode != "delay" or "sleep" not in what.split(":"):
                continue
            self.saw_delay = True
            self.pending = "owner"
            process = Path("/proc") / str(pid)
            if not (process / "exe").samefile(SWAYIDLE):
                continue
            status = (process / "status").read_text().splitlines()
            assert f"PPid:\t{self.daemon.pid}" in status
            self.pending = "session"
            assert manager("GetSessionByPID", "u", str(pid)) == self.session
            return pid

    def wait(self):
        owner = None
        try:
            owner = wait_for(self.owner)
            return owner
        finally:
            # Popen.__exit__ waits for the live desktop even on failure. Publish
            # only the pending sleep step before that wait, never the exception.
            if owner is None:
                (ROOT / self.pending).mkdir()


def inhibited():
    if (ROOT / "inhibited").exists():
        return True
    # Separate sites keep the failure visible through the line-only VM filter.
    assert not (ROOT / "early-exit").exists()
    assert not (ROOT / "listing").exists()
    assert not (ROOT / "delay").exists()
    assert not (ROOT / "owner").exists()
    assert not (ROOT / "session").exists()
    return False


def login(connector):
    assert os.getuid() == os.geteuid() == 1000 and os.ttyname(0) == "/dev/tty1"
    sid = SESSION.read_text().strip()
    assert sid.isascii() and sid.isalnum() and sid == os.environ["XDG_SESSION_ID"]
    session = manager("GetSession", "s", sid)
    assert manager("GetSessionByPID", "u", str(os.getpid())) == session
    entry = ConfigParser(interpolation=None)
    entry.read(INSTALLED / "yambaru.desktop")
    command = entry["Desktop Entry"]["Exec"]
    assert Path(command).is_absolute()
    base = (RUNTIME / "output.toml").read_text()
    assert connector in base
    # swayidle interprets these two fixed strings. No user data, extra shell
    # commands or unlock hook; capture only the real lock command's reply.
    lock = f"{YAM} lock"
    profile = ROOT / CONFIG
    profile.parent.mkdir(parents=True)
    profile.write_text(base + startup([str(SWAYIDLE), "-C", "/dev/null", "-w",
                                       "before-sleep", lock, "lock", f"{lock} >> {HOOK}"])
                       + "lock_display_off_seconds = 3\n")
    env = dict(os.environ, XDG_CONFIG_HOME=str(ROOT))
    with Popen([command], env=env) as daemon:
        publish_pid(daemon.pid)
        inhibitor = Inhibitor(daemon, session)
        owner = inhibitor.wait()
        (ROOT / "inhibited").touch()
        # Keep loginctl and the direct command in the actual tty1 login, not
        # the controller's service context. The root-owned FIFO only steps
        # this fixed sequence, never supplying a command or session ID.
        for action in ("lock-session", "unlock-session", "direct"):
            with GATE.open() as gate:
                assert gate.readline() == action + "\n"
            assert inhibitor.owner() == owner
            if action == "direct":
                DIRECT.write_bytes(check_output([YAM, "lock"], timeout=6))
            else:
                run(["loginctl", "--no-ask-password", action, sid], check=True, timeout=5)
            (ROOT / action).touch()
        # As in the X11 lock phase, leave the real locker and compositor in
        # place until the disposable guest is discarded.
        raise RuntimeError(f"locked desktop exited: {daemon.wait()}")


def step(action):
    # Bound a missing reader as well as a missing response.
    def send():
        try:
            fd = os.open(GATE, os.O_WRONLY | os.O_NONBLOCK)
        except OSError as error:
            if error.errno != ENXIO:
                raise
            return False
        with os.fdopen(fd, "w") as gate:
            gate.write(action + "\n")
        return True

    wait_for(send)
    wait_for((ROOT / action).exists)


def reply(path, epoch):
    def complete():
        if path.exists():
            data = path.read_bytes()
            if data.endswith(b"\n"):
                return json.loads(data)

    assert wait_for(complete) == {"version": 1, "id": 1, "type": "locked", "epoch": epoch}


def ready():
    state = native()
    assert state["active"] and state["lock"] in ("covering", "ready")
    head = single_head(state)
    assert head["presented_frame"] is None and head.get("workspace") is None
    return state["lock"] == "ready"


def workflow(mouse):
    start(export=False)
    check_environment()
    wait_for(inhibited)
    before = inventory()
    head, = before["state"]["outputs"]
    assert head["displayed"] and not HOOK.exists()
    step("lock-session")
    reply(HOOK, before["epoch"])
    # The receipt is for confirmed opaque coverage, not necessarily the UI.
    # Redaction must already hold; require the real private UI separately.
    hidden = inventory()
    assert hidden["epoch"] == before["epoch"] and hidden["revision"] > before["revision"]
    assert hidden["state"] == {"keyboard": None, "outputs": []}
    wait_for(ready)
    owner = locker()
    assert owner
    for action in ("unlock-session", "direct"):
        if action == "direct":
            sleeping = wait_for(standby)
        step(action)
        if action == "direct":
            reply(DIRECT, before["epoch"])
            assert not crtc_active()
            mouse.write(e.EV_REL, e.REL_X, 40)
            mouse.syn()
            wait_for(ready)
            assert crtc_active()
            assert single_head(native())["generation"] == sleeping["generation"]
        # An unlock notification isn't authentication. Even a transient
        # desktop publication followed by another lock changes this revision.
        assert ready() and locker() == owner and inventory() == hidden
    reply(HOOK, before["epoch"])


if __name__ == "__main__":
    require_guest()
    if len(sys.argv) == 3 and sys.argv[1] == "--login":
        login(sys.argv[2])
    elif len(sys.argv) == 1 and os.getuid() == os.geteuid() == 0:
        with devices(keys=KEYS) as (_, mouse), open_pad(), redirect_stdout(None):
            workflow(mouse)
        print("logind: repeated lock confirmed in standby and pointer woke the same output")
        print("logind: pilot sleep delay held, lock confirmed, unlock ignored, same locker on repeat")
    else:
        raise SystemExit("invalid logind guest invocation")
