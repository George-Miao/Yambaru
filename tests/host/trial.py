"""Run one private desktop on a spare console, never activate that console."""

import argparse
from contextlib import contextmanager, suppress
import ctypes
import json
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import monotonic

sys.path.insert(0, str(Path(__file__).resolve().parent))
from runner import (CONTROL, ERRORS, REAP, RETURN, Seat, login, private_runtime, require, retire_group,
                    scale_units, session)
from smoke import ACTIVE, discover, discover_vkms, initial_wait
from trial_profile import configure


STARTUP = 10
WATCHDOG = 6


@contextmanager
def cancellation():
    # Interrupt even an indefinite poll without raising during child startup.
    reader, writer = os.pipe2(os.O_CLOEXEC | os.O_NONBLOCK)

    def wake(*_):
        with suppress(BlockingIOError):
            os.write(writer, b"x")

    handlers = {sig: signal.signal(sig, wake)
                for sig in (signal.SIGHUP, signal.SIGTERM, signal.SIGINT)}
    try:
        yield reader
    finally:
        for sig, handler in handlers.items():
            signal.signal(sig, handler)
        os.close(writer)
        os.close(reader)


def foreground(console):
    # Reading also acknowledges the sysfs change notification on this fd.
    return os.pread(console.fileno(), 32, 0).decode("ascii").strip()


def enter(seat, console, stop):
    spare, original = "tty" + seat.test.vt, "tty" + seat.desktop.vt
    watch = select.poll()
    watch.register(console, select.POLLPRI)
    watch.register(stop, select.POLLIN)
    if foreground(console) == original:
        test = session("self")
        home = session(seat.desktop.id)
        if foreground(console) == original:
            require(seat.validate(test, home) == seat.desktop, "original desktop is not in front")
            print(f"Waiting on {spare}; {original} stays active.", flush=True)
            if any(fd == stop for fd, _ in watch.poll()) and foreground(console) == original:
                return False
    # Once the kernel selects the spare, let logind finish the transfer
    # even on cancellation. Otherwise restore() can see the old login
    # still active, return early and strand the operator on a blank VT.
    watch.unregister(stop)
    deadline = monotonic() + RETURN
    while True:
        require(foreground(console) == spare, "another VT took the foreground")
        active = seat.selected(deadline)
        if active == seat.test.id:
            require(seat.active(deadline) == seat.test, "spare login is no longer active")
            return not select.select([stop], [], [], 0)[0]
        require(active in ("", seat.desktop.id), "another login took the foreground")
        require(monotonic() < deadline, "logind did not activate this console")
        watch.poll(50)


def owns_console(seat, console):
    # A pending sysfs edge also vetoes return if the operator already
    # switched away and back while we were retiring the desktop.
    return not select.select([], [], [console], 0)[2] and foreground(console) == "tty" + seat.test.vt


def restore(seat, console):
    if not owns_console(seat, console):
        return
    deadline = monotonic() + RETURN
    if seat.active(deadline, returning=True) != seat.test:
        return

    def guard():
        require(owns_console(seat, console), "spare VT changed during return")

    # Validate both original login identities, then recheck the seat and
    # kernel foreground immediately before the one activation request.
    seat.switch(seat.test, deadline, before_activate=guard)
    original = "tty" + seat.desktop.vt
    require(foreground(console) == original, "original VT not restored")
    print(f"Returned to {original}.", flush=True)


def children():
    # CONFIG_PROC_CHILDREN is optional. Refuse before reporting readiness if
    # this kernel cannot enumerate the children a subreaper must clean up.
    return set(map(int, Path("/proc/thread-self/children").read_bytes().split()))


def dedicated_login(runtime):
    # systemd-run with PAMName=login leaves its PAM session helper as our
    # child across exec. It owns logout and must outlive the trial clients.
    inherited = children()
    require(all(Path(f"/proc/{pid}/comm").read_text().strip() == "(sd-pam)" for pid in inherited),
            "start the trial without background jobs")
    # An older smoke operator has no login lock. Never contact its socket.
    # In its presence require an otherwise empty, dedicated PAM scope.
    try:
        (runtime / CONTROL).lstat()
    except FileNotFoundError:
        return
    scope = login("show-session", "self", "-p", "Scope", "--value").strip()
    _, unified, path = Path("/proc/self/cgroup").read_text().strip().partition("0::/")
    group = Path("/sys/fs/cgroup") / path
    require(unified and scope and group.name == scope
            and set(map(int, (group / "cgroup.procs").read_text().split())) == inherited | {os.getpid()}
            and "nr_descendants 0" in (group / "cgroup.stat").read_text().splitlines(),
            "another operator may own this login; use a dedicated spare VT")


def retire_clients(inherited):
    # Clients detach with setsid(). The subreaper adopts their trees after
    # compositor exit. Signal the whole cohort before waiting on any one PID.
    graceful = monotonic() + 1
    for sig, deadline in ((signal.SIGTERM, graceful), (signal.SIGKILL, graceful + REAP)):
        while pids := children() - inherited:
            # Unreaped direct children retain their PIDs through this pass.
            for pid in pids:
                with suppress(ProcessLookupError):
                    os.kill(pid, sig)
            reaped = False
            for pid in pids:
                fd = os.pidfd_open(pid)
                try:
                    if select.select([fd], [], [], max(0, deadline - monotonic()))[0]:
                        os.waitpid(pid, 0)
                        reaped = True
                finally:
                    os.close(fd)
            if not reaped:
                break
        else:
            return
    raise RuntimeError("trial clients did not exit")


def connected(port):
    try:
        return port.read_text().strip() == "connected"
    except FileNotFoundError:
        return False


def unavailable(root, env, return_vt):
    # Snapshot replies come from the same thread as input and scanout. An
    # idle desktop needs no new frames, but must still answer this request.
    if not (Path(env["XDG_RUNTIME_DIR"]) / "yambaru.sock").is_socket():
        return "no trial socket"
    try:
        reply = subprocess.run(["yam", "snapshot"], cwd=root, env=env, timeout=1,
                               stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    except subprocess.TimeoutExpired:
        return "no snapshot reply"
    if reply.returncode or not reply.stdout:
        return "no snapshot reply"
    native = json.loads(reply.stdout)["native"]
    if reason := initial_wait(native, False):
        return reason
    # A power button or volume control can be an admitted keyboard too.
    keyboard = native.get("keyboard") or {}
    if not keyboard.get("vt_keys", 0) & (1 << (return_vt - 1)):
        return f"no keyboard for tty{return_vt}"
    return None


def run_desktop(command, root, env, console, stop, port, *, duration, return_vt):
    watch = select.poll()
    watch.register(stop, select.POLLIN)
    watch.register(console, select.POLLPRI)
    # PR_SET_CHILD_SUBREAPER covers detached grandchildren, without giving
    # this unprivileged process control of the surrounding login scope.
    require(ctypes.CDLL(None).prctl(36, 1, 0, 0, 0) == 0, "cannot supervise trial clients")
    inherited = children()
    started = monotonic()
    deadline = started + STARTUP
    confirmed = False
    child = subprocess.Popen(command, cwd=root, env=env, process_group=0)
    exited = None
    try:
        exited = os.pidfd_open(child.pid)
        watch.register(exited, select.POLLIN)
        while True:
            # Leave the VT edge unacknowledged for restore(). Connector
            # status has no pollable change event.
            ready = dict(watch.poll(1000))
            if ready:
                if console.fileno() in ready:
                    print("Trial VT changed.", flush=True)
                break
            if not connected(port):
                print("Trial display disconnected.", flush=True)
                break
            if duration is not None and monotonic() - started >= duration:
                print("Trial duration reached.", flush=True)
                break
            reason = unavailable(root, env, return_vt)
            if reason is None:
                if not confirmed:
                    print("Trial desktop ready.", flush=True)
                    confirmed = True
                deadline = monotonic() + WATCHDOG
            elif monotonic() >= deadline:
                raise RuntimeError(f"trial timed out: {reason}")
    finally:
        try:
            status = retire_group(child, exited)
        finally:
            retire_clients(inherited)
    if exited in ready and stop not in ready and console.fileno() not in ready:
        require(status == 0, f"trial desktop exited {status}")
        print("Trial desktop exited normally.", flush=True)


def desktop(seat, console, stop, root, args):
    if args.vkms:
        connector = discover_vkms(Path("/sys/bus/faux/devices/vkms/drm"))
    else:
        connector, _ = discover(Path("/sys/class/drm"))
    ports = [port for port in Path("/sys/class/drm").glob(f"card*-{connector}/status")
             if connected(port)]
    require(len(ports) == 1, "trial monitor changed during discovery")
    profile = configure(root, connector, args.scale, args.show_fps)
    env = dict(PATH=os.environ["PATH"], HOME=str(root), XDG_RUNTIME_DIR=str(root),
               LANG="C.UTF-8", SHELL="/bin/sh", LIBSEAT_BACKEND="logind",
               GTK_USE_PORTAL="0", GDK_BACKEND="wayland", NO_AT_BRIDGE="1")
    for key in ("USER", "LOGNAME", "XDG_DATA_DIRS", "XKB_CONFIG_ROOT", "FONTCONFIG_FILE"):
        if key in os.environ:
            env[key] = os.environ[key]
    command = ["yambaru", "--native", "--desktop",
               "--socket", "yambaru-0", "--config", profile]
    if args.vkms:
        command.extend(("--drm-driver", "vkms"))
    require(seat.active() == seat.test and owns_console(seat, console),
            "spare console lost before startup")
    if not select.select([stop], [], [], 0)[0]:
        run_desktop(command, root, env, console, stop, ports[0], duration=args.duration,
                    return_vt=int(seat.desktop.vt))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--scale", type=float, default=1.0, help="1 to 3, in steps of 1/120")
    parser.add_argument("--show-fps", action="store_true")
    parser.add_argument("--duration", type=int, metavar="SECONDS", help="limit the active trial, not the wait")
    parser.add_argument("--vkms", action="store_true", help="disposable test guest only")
    args = parser.parse_args()
    if args.duration is not None and args.duration <= 0:
        parser.error("--duration must be positive")
    args.scale = scale_units(args.scale) / 120
    os.umask(0o077)
    runtime = private_runtime()
    with cancellation() as stop, ACTIVE.open("rb", buffering=0) as console:
        seat = Seat.discover()
        with seat.claim():
            dedicated_login(runtime)
            try:
                require(int(seat.desktop.vt) <= 12, "original desktop needs a VT from tty1 to tty12")
                if not enter(seat, console, stop):
                    return
                with TemporaryDirectory(prefix="yambaru-trial-", dir=runtime) as directory:
                    desktop(seat, console, stop, Path(directory), args)
            finally:
                restore(seat, console)


if __name__ == "__main__":
    try:
        main()
    except ERRORS as error:
        sys.exit(f"yambaru-native-trial: {error}")
