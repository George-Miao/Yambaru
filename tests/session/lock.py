"""Exercise the installed locker and PAM on the disposable VKMS login only."""

from configparser import ConfigParser
from contextlib import contextmanager
import json
import os
from pathlib import Path
import resource
import secrets
from select import select
import signal
from subprocess import DEVNULL, PIPE, Popen, check_output, run
import sys
from time import monotonic, sleep
import tty

from evdev import ecodes as e

from desktop import KEYS, PID, chord, startup
from login import CONFIG, INSTALLED, check_environment, launch
from native import console_chord, devices, key
from navigation import spread
from pad import open_pad
from session import (
    LOG, RUNTIME, check_login, diagnostic, pilot, presented, single_head, start, vkms_port,
)


BUS = f"unix:path={RUNTIME}/bus"
SETTINGS = RUNTIME / "lock-settings"
PROFILE = SETTINGS / CONFIG
IDLE = PROFILE.with_suffix(".idle")
PROBE = RUNTIME / "lock-probe"
DENY = Path("/run/yambaru-deny")
RELEASE = Path("/run/yambaru-release")
DENIED = RUNTIME / "denied"
ENTERED = RUNTIME / "entered"


def require_guest():
    # An environment variable, an arbitrary VM or another session test is not
    # enough. Require both the boot opt-in and this exact installed store file.
    if not (__debug__ and Path(__file__).resolve().is_relative_to("/nix/store") and
            (INSTALLED / "lock-guest").samefile(__file__) and
            "yambaru.lock-test=1" in Path("/proc/cmdline").read_text().split() and
            Path("/run/start-yambaru").is_fifo() and
            (RUNTIME / "tty-session").stat().st_uid == 1000 and vkms_port().is_file()):
        raise SystemExit("requires the disposable lock guest")
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def login(connector):
    assert os.getuid() == 1000 and os.ttyname(0) == "/dev/tty1"
    entry = ConfigParser(interpolation=None)
    entry.read(INSTALLED / "yambaru.desktop")
    settings = (RUNTIME / "output.toml").read_text()
    assert connector in settings
    settings += f'''
rotation = 270
[[keyboard.extra_bindings]]
code = {e.KEY_I}
modifiers = ["super", "shift"]
action = "toggle-presentation"
'''
    settings += startup(["foot", "--app-id=probe", "--", sys.executable, __file__, "--reader"])
    settings += "screen_reader = true\n"
    PROFILE.parent.mkdir(parents=True)
    PROFILE.write_text(settings)
    IDLE.write_text(settings + "idle_lock_seconds = 3\nlock_display_off_seconds = 6\n")
    launch([entry["Desktop Entry"]["Exec"]], dict(
        os.environ, XDG_CONFIG_HOME=str(SETTINGS), DBUS_SESSION_BUS_ADDRESS=BUS))


def reader():
    # Direct child of foot, never a shell. Neither echo nor record input, even
    # on a broken compositor. Only the three unlocked checkpoints may advance.
    assert os.getuid() == 1000 and os.ttyname(0).startswith("/dev/pts/")
    assert "WAYLAND_SOCKET" not in os.environ and "WAYLAND_DEBUG" not in os.environ
    tty.setraw(0)
    PROBE.write_text("ready")
    for expected, stage in ((b"a", "before"), (b"b", "manual"), (b"c", "idle")):
        if os.read(0, 1) != expected:
            PROBE.write_text("unexpected input")
            raise SystemExit(1)
        PROBE.write_text(stage)
        os.write(1, b".")
    signal.pause()


def press(keyboard, code):
    for down in (True, False):
        key(keyboard, code, down)


def probe(keyboard, code, previous, stage):
    # Avoid verbose snapshot helpers even after PAM: on a regression a failing
    # test must not print a seat, key event or application input.
    def focused(expected, after=None):
        deadline = monotonic() + 8
        while True:
            state = native()
            assert "lock" not in state
            visible = presented(state, after)
            reader = visible and PROBE.exists()
            matched = reader and PROBE.read_text() == expected
            idle = matched and single_head(state)["workspace"]["mode"] == "idle"
            focus = idle and state["seat"]["focus"] is not None
            if focus and not state["seat"]["keys_down"]:
                return single_head(state)["presented_frame"]
            sleep(0.02)
            if monotonic() >= deadline:
                break

        # Identify the first failed gate of the last sample by line number.
        # Never query a newer snapshot or include values in diagnostics.
        if not state["active"]:
            raise TimeoutError("inactive session")
        if not state["outputs"]:
            raise TimeoutError("missing output")
        if not visible:
            raise TimeoutError("pending presentation")
        if not reader:
            raise TimeoutError("missing reader")
        if not matched:
            raise TimeoutError("reader checkpoint")
        if not idle:
            raise TimeoutError("workspace transition")
        if not focus:
            raise TimeoutError("missing focus")
        raise TimeoutError("pending release")

    frame = focused(previous)
    press(keyboard, code)
    focused(stage, frame)
    event = inventory()
    head, = event["state"]["outputs"]
    assert head["displayed"] and event["state"]["keyboard"] == head["key"]
    return event


def inventory():
    return json.loads(check_output(["yam", "desktop"], stderr=DEVNULL, timeout=3, **pilot()))


class Stream:
    def __init__(self, process):
        self.process = process
        self.fd = process.stdout.fileno()
        self.pending = b""

    def read(self, deadline):
        while b"\n" not in self.pending:
            remaining = deadline - monotonic()
            if remaining <= 0 or not select([self.fd], [], [], remaining)[0]:
                raise TimeoutError("yam stream")
            chunk = os.read(self.fd, 4096)
            if not chunk:
                raise EOFError("yam stream disconnected")
            self.pending += chunk
        line, _, self.pending = self.pending.partition(b"\n")
        return json.loads(line)

    def quiet(self):
        # Include read-ahead, partial lines and EOF. Waybar also clears on exit.
        assert self.process.poll() is None
        assert not self.pending and not select([self.fd], [], [], 0)[0]


@contextmanager
def stream(*args):
    # Unlike the app workflow, don't log even malformed replies on failure.
    with Popen(["yam", *args], stdout=PIPE, stderr=DEVNULL, **pilot()) as process:
        try:
            yield Stream(process)
            assert process.wait(timeout=5) == 0
        finally:
            if process.poll() is None:
                process.kill()


@contextmanager
def provider():
    options = pilot()
    del options["env"]["WAYLAND_DISPLAY"]
    options["env"]["DBUS_SESSION_BUS_ADDRESS"] = BUS
    with Popen(["yambaru-listen"], stdin=DEVNULL, stdout=PIPE, stderr=DEVNULL, **options) as process:
        try:
            yield Stream(process)
        finally:
            if process.poll() is None:
                process.kill()


class Status:
    def __init__(self, watch, bar):
        self.watch = watch
        self.bar = bar
        self.epoch = None
        self.revision = -1

    def match(self, target):
        deadline = monotonic() + 8
        if self.epoch is None:
            self.epoch = target["epoch"]
        assert self.epoch == target["epoch"] and self.revision < target["revision"]
        while True:
            event = self.watch.read(deadline)
            assert event["type"] == "desktop" and event["epoch"] == self.epoch
            assert self.revision < event["revision"] <= target["revision"]
            self.revision = event["revision"]
            if self.revision == target["revision"]:
                assert event["state"] == target["state"]
                return
            # When entering lock, never skip an earlier clear and a transient
            # restoration in favor of a later, apparently safe snapshot.
            if not target["state"]["outputs"]:
                assert event["state"]["outputs"]

    def shown(self, target, *, presenting=False):
        self.match(target)
        assert target["state"].get("presenting", False) is presenting
        suffix = " · Presenting" if presenting else ""
        head, = target["state"]["outputs"]
        view = head["displayed"]
        number, workspace = next((i, w) for i, w in enumerate(head["workspaces"], 1)
                                 if w["key"] == view["workspace"])
        owner, = [p for p in workspace["placements"] if p["displayed"]]
        assert owner["focused"] and owner["controller"]
        deadline = monotonic() + 8
        while True:
            line = self.bar.read(deadline)
            fields = line["tooltip"].split(" · ")
            if (line["text"] == f"{number} {view['layout']}{suffix}" and
                    f"Output: {head['connector']}" in fields and
                    f"Keyboard: {head['connector']}" in fields and
                    "Placements: 1" in fields and "Focused" in fields):
                assert line["class"] in ("active", "urgent")
                assert ("Automatic lock paused" in fields) is presenting
                assert self.watch.process.poll() is None and self.bar.process.poll() is None
                return

    def hide(self):
        def redacted():
            event = inventory()
            assert event["epoch"] == self.epoch
            if event["revision"] > self.revision and not event["state"]["outputs"]:
                assert event["state"] == {"outputs": [], "keyboard": None}
                return event

        self.hidden = wait_for(redacted)
        observed = monotonic()
        self.match(self.hidden)
        assert self.bar.read(monotonic() + 8) == {"text": "", "tooltip": "", "class": ""}
        self.quiet()
        return observed

    def quiet(self):
        # Both streams deduplicate unchanged redaction. No queued output is
        # allowed between the first clear and submission to PAM.
        self.watch.quiet()
        self.bar.quiet()

    def quiet_until(self, deadline):
        # Check buffered bytes as well as the live pipes. Any output before
        # the boundary (even a partial row or EOF) breaks the quiet interval.
        self.quiet()
        remaining = deadline - monotonic()
        assert remaining > 0
        readable, _, _ = select([self.watch.fd, self.bar.fd], [], [], remaining)
        assert not readable and monotonic() >= deadline


def wait_for(condition):
    deadline = monotonic() + 8
    while monotonic() < deadline:
        result = condition()
        if result:
            return result
        sleep(0.02)
    raise TimeoutError(condition.__name__)


def native():
    # Locked snapshots deliberately withhold presentation and input details.
    # Don't run the unlocked session helper's signal assertions or print them.
    reply = check_output(["yam", "snapshot"], stderr=DEVNULL, timeout=3, **pilot())
    return json.loads(reply)["native"]


def covered(status, *, disconnected=False):
    def confirmed():
        state = native()
        assert state["lock"] in ("covering", "ready") and state.get("keyboard") is None
        assert {"last_gesture", "grab_owner"}.isdisjoint(state["seat"])
        if disconnected:
            return not state["outputs"] and state["lock"] == "covering"
        if state["lock"] == "ready":
            head = single_head(state)
            assert head["presented_frame"] is None and head.get("workspace") is None
            return head

    head = wait_for(confirmed)
    # Equal empty states keep their revision. Even a coalesced publication of
    # the desktop followed by a new cover would have advanced this barrier.
    current = inventory()
    for field in ("epoch", "revision", "state"):
        assert current[field] == status.hidden[field]
    status.quiet()
    return head


def crtc_active():
    # Independent KMS evidence from the disposable guest's sole VKMS head.
    # The route must remain enabled even while scanout is inactive.
    minor = vkms_port().parent.parent.name.removeprefix("card")
    assert minor.isdecimal()
    state = (Path("/sys/kernel/debug/dri") / minor / "state").read_text()
    fields = [line.strip() for line in state.splitlines()]
    assert "enable=1" in fields
    active, = [line for line in fields if line.startswith("active=")]
    assert active in ("active=0", "active=1")
    return active == "active=1"


def standby():
    if not crtc_active():
        state = native()
        assert state["active"] and state["lock"] == "covering"
        head = single_head(state)
        assert head["presented_frame"] is None and head.get("workspace") is None
        return head


def replug(status, *, asleep=False):
    old = wait_for(standby) if asleep else covered(status)
    port = vkms_port()
    for action in ("off", "detect"):
        port.write_text(action + "\n")
        run(["udevadm", "trigger", "--action=change", "--subsystem-match=drm"], check=True)
        if action == "off":
            covered(status, disconnected=True)
    new = covered(status)
    assert new["connector"] == old["connector"] and new["generation"] > old["generation"]
    print("lock: confirmed new VKMS generation", new["generation"])


def locked_vt_roundtrip(status, keyboard=None, *, asleep=False):
    require_guest()
    old = wait_for(standby) if asleep else covered(status)
    owner = locker()
    assert owner

    def inactive():
        state = native()
        assert state["lock"] in ("covering", "ready") and state.get("keyboard") is None
        if state["active"]:
            return False
        assert not state["outputs"] and state["lock"] == "covering"
        assert not state["pads"] and state["seat"]["focus"] is None
        return True

    if asleep:
        # Force the first chord to span wake and a fresh scanout. Do not
        # release or replay Ctrl to help the compositor recover its state.
        assert inventory() == status.hidden and not crtc_active()
        status.quiet()
        key(keyboard, e.KEY_LEFTCTRL, True)
        wait_for(crtc_active)
        key(keyboard, e.KEY_LEFTALT, True)
        press(keyboard, e.KEY_F2)
        key(keyboard, e.KEY_LEFTALT, False)
        key(keyboard, e.KEY_LEFTCTRL, False)
    elif keyboard is None:
        run(["chvt", "2"], check=True, timeout=5)
    else:
        console_chord(keyboard, e.KEY_F2)
    wait_for(inactive)
    assert Path("/sys/class/tty/tty0/active").read_text().strip() == "tty2"
    assert inventory() == status.hidden and locker() == owner
    status.quiet()
    run(["chvt", "1"], check=True, timeout=5)
    new = covered(status)
    check_login()
    assert new["connector"] == old["connector"] and new["generation"] > old["generation"]
    assert locker() == owner and PROBE.read_text() == ("manual" if asleep else "before")
    if asleep:
        print("lock: the first Ctrl+Alt+F2 chord switched from confirmed standby")
    print("lock: VT return restored the private locker on a fresh covered output")


def locker():
    # The pinned Nix launcher execs a sibling payload. Match the running
    # locker, never the short-lived wrapper during replacement.
    wrapper = (INSTALLED / "swaylock").resolve(strict=True)
    assert wrapper.is_relative_to("/nix/store")
    payload = wrapper.with_name(".swaylock-wrapped")
    assert payload.is_file()

    # Only the test compositor's direct children. swaylock may itself fork a
    # PAM helper; that is not the process which owns the private Wayland role.
    daemon = Path("/proc") / PID.read_text()
    children = (daemon / "task").glob("*/children")
    for path in children:
        try:
            pids = path.read_text().split()
        except FileNotFoundError:
            continue  # A worker exited.
        for pid in pids:
            process = Path("/proc") / pid
            exe = (process / "exe").resolve()
            if exe != payload:
                continue
            assert process.stat().st_uid == 1000
            entries = (process / "environ").read_bytes().split(b"\0")
            env = dict(item.split(b"=", 1) for item in entries if item)
            assert {b"WAYLAND_DISPLAY", b"DISPLAY", b"WAYLAND_DEBUG"}.isdisjoint(env)
            fd = process / "fd" / str(int(env[b"WAYLAND_SOCKET"]))
            assert fd.is_socket()
            return int(pid), fd.stat().st_ino


def replace_locker(keyboard, status):
    covered(status)
    owner = locker()
    assert owner
    # No Enter, no shell-producing shortcut. The raw reader rejects even one
    # stray byte. Discard this partial input by losing the locker, not by PAM.
    press(keyboard, e.KEY_D)
    chord(keyboard, e.KEY_Q)
    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_Q)
    covered(status)
    assert PROBE.read_text() == "manual"
    fd = os.pidfd_open(owner[0])
    try:
        assert locker() == owner
        signal.pidfd_send_signal(fd, signal.SIGKILL)
        assert select([fd], [], [], 5)[0]
    finally:
        os.close(fd)
    # See a fresh peer first, then require its confirmed UI, never a cached
    # ready snapshot from the dead owner.
    replacement = wait_for(locker)
    assert replacement[0] != owner[0] and replacement[1] != owner[1]
    covered(status)
    assert locker() == replacement
    print("lock: shortcuts suppressed and private locker replaced")


def authenticate(keyboard, password, status, *, wake=False):
    owner = locker()
    assert owner

    def unchanged():
        covered(status)
        assert locker() == owner

    def submit():
        check_login()
        unchanged()
        for digit in password:
            press(keyboard, e.KEY_1 + digit - ord("1"))
        status.quiet()
        press(keyboard, e.KEY_ENTER)

    # Both lock paths get a fresh, deterministic guest policy denial. Only
    # the policy changes; the ordinary PAM account and input are identical.
    assert not DENIED.exists() and not ENTERED.exists()
    with DENY.open("x") as policy:
        policy.write("pilot\n")
    DENY.chmod(0o644)
    os.mkfifo(RELEASE, 0o644)
    RELEASE.chmod(0o644)
    submit()
    wait_for(DENIED.is_dir)
    unchanged()

    # Enter is ignored while validating. Observe both feeds across the UI
    # delay. Elapsed time is not evidence of a rejection.
    status.quiet_until(monotonic() + 4)
    assert not ENTERED.exists()
    if wake:
        # This printable key must not become part of the next PAM input.
        # The same private UI must resume, not a fresh locker or output.
        before = wait_for(standby)
        assert inventory() == status.hidden and locker() == owner
        press(keyboard, e.KEY_D)
        after = covered(status)
        assert crtc_active() and before["generation"] == after["generation"]
        print("lock: standby preserved the connector and resumed the same locker")
    DENY.write_text("")
    submit()

    # swaylock's serial PAM loop exits on success. Only a completed denial
    # can reach the next invocation. It must still be held before normal PAM.
    wait_for(ENTERED.is_dir)
    unchanged()
    fd = os.open(RELEASE, os.O_WRONLY | os.O_NONBLOCK)
    try:
        written = os.write(fd, b"1")
        assert written == 1
    finally:
        os.close(fd)
    wait_for(lambda: "lock" not in native())
    RELEASE.unlink()
    DENY.unlink()
    ENTERED.rmdir()
    DENIED.rmdir()


def exercise(keyboard, pad, status, feedback):
    # Establish a public gesture before typing suppression can take effect.
    spread(pad)
    wait_for(lambda: native()["seat"].get("last_gesture") == {
        "kind": "pinch", "fingers": 2, "route": "client", "state": "ended",
    })
    status.shown(probe(keyboard, e.KEY_A, "ready", "before"))
    assert feedback.read(monotonic() + 8) is True

    def presenting():
        event = inventory()
        if event["state"].get("presenting") and not native()["seat"]["keys_down"]:
            return event

    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_I)
    status.shown(wait_for(presenting), presenting=True)
    # Disposable account only. No fixture, argv, environment, shell or output
    # contains this value. Use the ordinary guest shadow/PAM path.
    password = bytes(ord("1") + secrets.randbelow(9) for _ in range(14))
    run(["chpasswd"], input=b"pilot:" + password + b"\n", stdout=DEVNULL, stderr=DEVNULL,
        check=True, timeout=5)
    chord(keyboard, e.KEY_L)
    status.hide()
    assert feedback.read(monotonic() + 8) is False
    replug(status)
    locked_vt_roundtrip(status)
    locked_vt_roundtrip(status, keyboard)
    feedback.quiet()
    authenticate(keyboard, password, status)

    visible = probe(keyboard, e.KEY_B, "before", "manual")
    assert "last_gesture" not in native()["seat"]
    status.shown(visible)
    assert feedback.read(monotonic() + 8) is True
    print("lock: manual lock ended presentation on both status feeds")
    offset = LOG.stat().st_size
    daemon = os.pidfd_open(int(PID.read_text()))
    try:
        check_login()
        IDLE.replace(PROFILE)
        # Enabling the timeout starts a new interval when HUP is applied.
        # Arm both streams before delivery, not after reading the diagnostic.
        status.quiet()
        not_before = monotonic() + 3
        signal.pidfd_send_signal(daemon, signal.SIGHUP)
    finally:
        os.close(daemon)
    status.quiet_until(not_before - 0.2)
    # A fresh, still-visible receipt in the last 200ms must match even the
    # revision. A late sample or a clear/restore cycle fails the check.
    assert inventory() == visible
    status.quiet_until(not_before)
    observed = status.hide()
    assert observed >= not_before
    assert feedback.read(monotonic() + 8) is False
    diagnostic(offset, "yambaru: config reload accepted")
    replace_locker(keyboard, status)
    replug(status, asleep=True)
    assert crtc_active()
    print("lock: unplug during standby restored a fresh covered output")
    locked_vt_roundtrip(status, keyboard, asleep=True)
    feedback.quiet()
    authenticate(keyboard, password, status, wake=True)
    status.shown(probe(keyboard, e.KEY_C, "manual", "idle"))
    assert feedback.read(monotonic() + 8) is True
    print("lock: AT-SPI provider retired and returned across manual and idle locks")
    print("lock: PAM restored input to the same application after manual and idle lock")
    offset = LOG.stat().st_size
    chord(keyboard, e.KEY_LEFTSHIFT, e.KEY_Q)
    diagnostic(offset, "desktop: clean exit")


if __name__ == "__main__":
    require_guest()
    if len(sys.argv) == 3 and sys.argv[1] == "--login":
        login(sys.argv[2])
    elif sys.argv[1:] == ["--reader"]:
        reader()
    elif len(sys.argv) == 1 and os.getuid() == os.geteuid() == 0:
        with devices(keys=KEYS) as (keyboard, _), open_pad() as pad:
            start(export=False, rotation=270)
            check_environment()
            with stream("desktop", "--watch") as watch, stream("waybar") as bar, provider() as feedback:
                exercise(keyboard, pad, Status(watch, bar), feedback)
    else:
        raise SystemExit("invalid lock guest invocation")
