"""Opt-in local console operator for one fixed, unprivileged native trial at a time."""

import fcntl
import math
import os
from pathlib import Path
import re
import select
import signal
import socket
import stat
import struct
import subprocess
import sys
import threading
import time
from contextlib import contextmanager, suppress
from dataclasses import dataclass


SMOKE = Path(__file__).resolve().with_name("smoke.py")
CONTROL = "yambaru-native-smoke.sock"
LIMIT = 45
GRACE = 4
REAP = 1
RETURN = 6
OUTPUT = 8192
# A distinct first byte keeps even a short read by an older runner inert.
DESKTOP_VERIFY = b"desktop-verify"
CADENCE = b"cadence"
CADENCE_PASS = b"PASS cadence: small and full presented."
PAIRS = (b"verify", DESKTOP_VERIFY)
PAIR = struct.Struct("!HH")
DESKTOP_PASS = b"PASS desktop: workspace and focused foot presented across reloads."
ERRORS = (OSError, RuntimeError, subprocess.SubprocessError)


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def login(*args, deadline=None):
    timeout = 2 if deadline is None else min(2, max(0, deadline - time.monotonic()))
    return subprocess.check_output(
        ["loginctl", "--no-ask-password", "--no-pager", *args],
        stdin=subprocess.DEVNULL, text=True, timeout=timeout,
        env={"PATH": os.environ["PATH"], "LC_ALL": "C"},
    )


def session(name, deadline=None):
    fields = "Id User Leader Seat Remote Class VTNr TTY Type State Active LockedHint"
    args = [arg for key in fields.split() for arg in ("-p", key)]
    text = login("show-session", name, "--all", *args, deadline=deadline)
    return dict(line.split("=", 1) for line in text.splitlines())


@dataclass(frozen=True)
class Login:
    id: str
    leader: str
    vt: str
    kind: str

    @classmethod
    def read(cls, info, *, console=False):
        vt = info.get("VTNr", "")
        kind = info.get("Type")
        local = (info.get("User") == str(os.getuid()) and info.get("Seat") == "seat0"
                 and info.get("Remote") == "no" and info.get("State") in ("active", "online")
                 and info.get("Class") in ("user", "user-early", "user-light", "user-early-light"))
        valid = (info.get("Id", "").isalnum() and info.get("Leader", "").isdigit()
                 and vt.isdecimal() and 0 < int(vt) <= 63
                 and (info.get("TTY") == "tty" + vt or (not console and info.get("TTY") == ""))
                 and (kind == "tty" if console else kind in ("wayland", "x11")))
        require(local and valid, "expected a local user login on a real VT")
        return cls(info["Id"], info["Leader"], vt, kind)


@dataclass(frozen=True)
class Seat:
    test: Login
    desktop: Login

    @classmethod
    def discover(cls):
        require(os.isatty(0), "requires a spare console login")
        test = Login.read(session("self"), console=True)
        require(os.ttyname(0) == "/dev/tty" + test.vt, "stdin is not the login VT")
        sessions = login("show-seat", "seat0", "-p", "Sessions", "--value").split()
        return cls.pair(test, map(session, sessions))

    @classmethod
    def pair(cls, test, sessions):
        desktops = [s for s in sessions if s.get("Type") in ("wayland", "x11")
                    and s.get("User") == str(os.getuid())]
        require(len(desktops) == 1, "expected one original graphical desktop")
        desktop = Login.read(desktops[0])
        require(desktop.vt != test.vt and desktop.id != test.id, "use a separate VT")
        return cls(test, desktop)

    @contextmanager
    def claim(self):
        # One operator per PAM login. Independent opens of the same leader
        # directory conflict even if both commands inherited the same tty fd.
        fd = os.open(f"/proc/{self.test.leader}", os.O_DIRECTORY | os.O_RDONLY)
        try:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError as error:
                raise RuntimeError("a native trial already owns this login") from error
            yield
        finally:
            os.close(fd)

    def active(self, deadline=None, *, returning=False):
        return self.validate(session("self", deadline), session(self.desktop.id, deadline), returning)

    def validate(self, test, desktop, returning=False):
        require(Login.read(test, console=True) == self.test and
                Login.read(desktop) == self.desktop, "session changed")
        if not returning:
            require(desktop.get("LockedHint") == "no", "desktop locked or lock state unknown")
        def state(info):
            return info.get("Active"), info["State"]

        if state(test) == ("yes", "active") and state(desktop) == ("no", "online"):
            return self.test
        if state(test) == ("no", "online") and state(desktop) == ("yes", "active"):
            return self.desktop
        raise RuntimeError("unexpected active seat")

    def activation(self, source, current):
        require(current == source.id, "active seat changed")
        return self.desktop if source == self.test else self.test

    def selected(self, deadline):
        return login("show-seat", "seat0", "-p", "ActiveSession", "--value",
                     deadline=deadline).strip()

    def switch(self, source, deadline, *, before_activate=None):
        # Session properties are separate calls. Recheck the seat itself
        # immediately before activation, including on the return path.
        target = self.activation(source, self.selected(deadline))
        if before_activate:
            before_activate()
        login("activate", target.id, deadline=deadline)
        until = min(deadline, time.monotonic() + 3)
        while self.selected(until) != target.id:
            require(time.monotonic() < until, "VT activation timed out")
            time.sleep(0.05)
        require(self.active(deadline, returning=target == self.desktop) == target, "seat changed")

    def restore(self, deadline):
        # Never pull the seat back from a different session or unlock anything.
        if self.active(deadline, returning=True) == self.test:
            self.switch(self.test, deadline)


def check_request(peer, stopping, deadline):
    require(not stopping.is_set(), "trial cancelled")
    require(not select.select([peer], [], [], 0)[0], "requester gone or sent extra data")
    require(time.monotonic() < deadline, "trial timed out")


def smoke(peer, stopping, deadline, seat, flags):
    check_request(peer, stopping, deadline - GRACE - REAP)
    command = [sys.executable, "-I", "-B", SMOKE, *flags]
    keys = ("PATH", "HOME", "XDG_RUNTIME_DIR", "XDG_DATA_DIRS", "FONTCONFIG_FILE", "XKB_CONFIG_ROOT")
    child = subprocess.Popen(
        command, cwd="/", process_group=0, env={k: os.environ[k] for k in keys if k in os.environ},
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    )
    return monitor(child, peer, stopping, deadline, seat)


def retire_group(child, exited, deadline=math.inf):
    # Keep the zombie and its PGID reserved until the last group signal.
    try:
        if exited is not None and not select.select([exited], [], [], 0)[0]:
            with suppress(ProcessLookupError):
                os.killpg(child.pid, signal.SIGTERM)
            grace = min(GRACE, max(0, deadline - REAP - time.monotonic()))
            select.select([exited], [], [], grace)
    finally:
        if exited is not None:
            os.close(exited)
        with suppress(ProcessLookupError):
            os.killpg(child.pid, signal.SIGKILL)
        status = child.wait(timeout=min(REAP, max(0, deadline - time.monotonic())))
    return status


def monitor(child, peer, stopping, deadline, seat):
    cutoff = deadline - GRACE - REAP
    output = bytearray()
    exited = None
    try:
        exited = os.pidfd_open(child.pid)
        watched = [child.stdout, peer, exited]
        check_at = time.monotonic() + 1
        while True:
            check_request(peer, stopping, cutoff)
            if time.monotonic() >= check_at:
                require(seat.active(cutoff) == seat.test, "test seat lost")
                check_at = time.monotonic() + 1
            wait = max(0, min(0.1, cutoff - time.monotonic()))
            ready = select.select(watched, [], [], wait)[0]
            check_request(peer, stopping, cutoff)
            if child.stdout in ready:
                chunk = os.read(child.stdout.fileno(), OUTPUT + 1)
                output.extend(chunk)
                require(len(output) <= OUTPUT, "excessive smoke output")
                if not chunk:
                    watched.remove(child.stdout)
            elif exited in ready:
                break
    finally:
        child.stdout.close()
        status = retire_group(child, exited, deadline)
    require(status == 0, f"trial exited {status}: {output.decode(errors='replace')}")
    return bytes(output)


def trial(peer, stopping, seat, flags, *, verify=False):
    deadline = time.monotonic() + LIMIT
    cutoff = deadline - RETURN - GRACE - REAP

    def admitted():
        check_request(peer, stopping, cutoff)

    admitted()
    require(seat.active(cutoff) == seat.desktop, "original desktop not active")
    admitted()
    try:
        seat.switch(seat.desktop, cutoff, before_activate=admitted)
        output = smoke(peer, stopping, deadline - RETURN, seat, flags)
    finally:
        seat.restore(deadline)
    if verify:
        # Restoration must work even when locked. A verified return additionally
        # requires the original unlocked desktop and the same live requester.
        check_request(peer, stopping, deadline)
        require(seat.active(deadline) == seat.desktop, "original desktop not restored")
        check_request(peer, stopping, deadline)
        require(output.strip(), "empty smoke report")
    return output


def reply(peer, message):
    with peer, suppress(OSError):
        peer.send(message)


def require_desktop(report):
    # Validate the original bytes, before decoding or stripping whitespace.
    lines = [line for line in report.split(b"\n") if b"PASS desktop:" in line]
    require(lines == [DESKTOP_PASS], "expected exactly one desktop PASS line per trial")


def require_cadence(report):
    require(report.splitlines()[-1:] == [CADENCE_PASS], "missing cadence PASS")


def verify_pair(run, desktop):
    def checked(number):
        try:
            report = run()
            if desktop:
                require_desktop(report)
            return report
        except ERRORS as error:
            raise RuntimeError(f"Trial {number}/2: {error}") from error

    # Don't activate the console again if the first report lacked proof.
    first = checked(1)
    second = checked(2)
    return b"".join((PAIR.pack(len(first), len(second)), first, second))


def serve_trial(peer, stopping, seat, flags, retired, command):
    try:
        if command == CADENCE:
            output = trial(peer, stopping, seat, flags, verify=True)
            require_cadence(output)
        elif command in PAIRS:
            output = verify_pair(lambda: trial(peer, stopping, seat, flags, verify=True),
                                 command == DESKTOP_VERIFY)
        else:
            output = trial(peer, stopping, seat, flags)
        result = b"ok\n" + output
    except ERRORS as error:
        reason = str(error)
        print(reason, file=sys.stderr, flush=True)
        result = b"error: " + reason.encode()[:OUTPUT]
    finally:
        # trial() has completed its return path. Publish this before a peer
        # can receive the result and immediately submit another request.
        retired.set()
    reply(peer, result)


def same_user(peer):
    creds = peer.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("iII"))
    return struct.unpack("iII", creds)[1] == os.getuid()


@contextmanager
def endpoint(path, prepare):
    with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as server:
        server.bind(str(path))
        owned = path.lstat()
        try:
            path.chmod(0o600)
            prepare()
            server.listen(1)
            server.settimeout(0.25)
            yield server
        finally:
            with suppress(FileNotFoundError):
                if os.path.samestat(owned, path.lstat()):
                    path.unlink()


def serve(server, seat, stopping, flags):
    worker = None
    retired = threading.Event()
    stop = None
    try:
        while not stopping.is_set():
            try:
                peer, _ = server.accept()
            except TimeoutError:
                continue
            peer.settimeout(0.25)
            try:
                # Read one past the longest opcode so a truncated suffix can
                # never turn a malformed packet into a valid command.
                request = peer.recv(len(DESKTOP_VERIFY) + 1) if same_user(peer) else b""
            except OSError:
                peer.close()
                continue
            if request == b"stop":
                stop = peer
                break
            if request not in (b"run", CADENCE, *PAIRS):
                reply(peer, b"invalid request")
            elif worker and not retired.is_set():
                reply(peer, b"busy")
            elif (request == CADENCE) != ("--cadence" in flags):
                reply(peer, b"cadence requires arm --cadence" if request == CADENCE
                      else b"armed for cadence only")
            elif request == DESKTOP_VERIFY and "--desktop" not in flags:
                reply(peer, b"desktop-verify requires arm --desktop")
            else:
                if worker:
                    worker.join()
                retired.clear()
                args = peer, stopping, seat, flags, retired, request
                worker = threading.Thread(target=serve_trial, args=args)
                worker.start()
    finally:
        stopping.set()
        if worker:
            worker.join()
        if stop:
            reply(stop, b"ok\nstopped")


def scale_units(scale):
    require(1 <= scale <= 3, "scale must be in 1..=3")
    units = round(scale * 120)
    exact = units / 120
    require(math.nextafter(exact, 0) <= scale <= math.nextafter(exact, math.inf),
            "scale must be in steps of 1/120")
    return units


def parse(args):
    # Only the console operator selects trial options. The socket accepts no flags.
    cadence = "arm --cadence [--scale SCALE] [--vkms | --dmabuf /dev/dri/renderD<N>]"
    if args[:2] == ["arm", "--cadence"]:
        options = args[2:]
        scale = 1.0
        if options[:1] == ["--scale"]:
            require(len(options) >= 2, "missing scale")
            try:
                scale = float(options[1])
            except ValueError as error:
                raise RuntimeError("invalid scale") from error
            options = options[2:]
        require(options in ([], ["--vkms"]) or
                (len(options) == 2 and options[0] == "--dmabuf"
                 and re.fullmatch(r"/dev/dri/renderD[0-9]+", options[1])),
                f"usage: yambaru-native-smoke {cadence}")
        units = scale_units(scale)
        return "arm", ("--cadence", str(units), *options)
    flags = tuple(flag for flag in ("--desktop", "--require-pad", "--vkms") if flag in args[1:])
    require(args in (["run"], ["verify"], ["desktop-verify"], ["cadence"], ["stop"]) or
            (args[:1] == ["arm"] and len(args) == len(flags) + 1),
            "usage: yambaru-native-smoke arm [--desktop] [--require-pad] [--vkms] "
            f"| {cadence} | run | verify | desktop-verify | cadence | stop")
    return args[0], flags


def request(peer, action):
    command = action.encode()
    verify = command in PAIRS
    peer.send(command)
    peer.settimeout((2 if verify else 1) * LIMIT + 20)
    capacity = 3 + PAIR.size + 2 * OUTPUT if verify else OUTPUT + 32
    result, _, flags, _ = peer.recvmsg(capacity)
    require(not flags & socket.MSG_TRUNC, "excessive runner response")
    if action in ("verify", "cadence") and result == b"invalid request":
        raise RuntimeError(f"{action} requires re-arming with an updated runner")
    if not result.startswith(b"ok\n"):
        raise RuntimeError(result.decode(errors="replace") or "runner disconnected")
    output = result[3:]
    if not verify:
        require(len(output) <= OUTPUT, "excessive runner response")
        if command == CADENCE:
            require_cadence(output)
        return output.decode(errors="replace").rstrip()

    require(len(output) >= PAIR.size, "missing trial reports")
    first, second = PAIR.unpack_from(output)
    require(0 < first <= OUTPUT and 0 < second <= OUTPUT and
            len(output) == PAIR.size + first + second, "invalid trial reports")
    def text(report):
        if command == DESKTOP_VERIFY:
            require_desktop(report)
        return report.decode(errors="replace").rstrip()

    left = text(output[PAIR.size:PAIR.size + first])
    right = text(output[PAIR.size + first:])
    require(left and right, "empty trial report")
    return (f"Trial 1/2\n{left}\nTrial 2/2\n{right}\n"
            "PASS two trials; desktop restored after each.")


def private_runtime():
    require(0 not in os.getresuid() and len(set(os.getresuid())) == 1, "ordinary user required")
    runtime = Path(os.environ.get("XDG_RUNTIME_DIR", ""))
    require(runtime.is_absolute(), "missing XDG_RUNTIME_DIR")
    info = runtime.lstat()
    require(stat.S_ISDIR(info.st_mode) and info.st_uid == os.getuid() and
            stat.S_IMODE(info.st_mode) == 0o700, "private runtime directory required")
    return runtime


def main(args):
    action, flags = parse(args)
    path = private_runtime() / CONTROL
    if action == "arm":
        os.umask(0o077)
        stopping = threading.Event()
        for sig in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
            signal.signal(sig, lambda *_: stopping.set())
        seat = Seat.discover()
        with seat.claim(), endpoint(path, lambda: seat.restore(time.monotonic() + RETURN)) as server:
            print("Native smoke runner armed", flush=True)
            serve(server, seat, stopping, flags)
        return 0

    with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as peer:
        peer.settimeout(1)
        peer.connect(str(path))
        require(same_user(peer), "wrong runner owner")
        print(request(peer, action))
        return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except ERRORS as error:
        sys.exit(f"yambaru-native-smoke: {error}")
