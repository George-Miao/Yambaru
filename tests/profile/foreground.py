"""One foreground profile on a dedicated spare login. Never run from a desktop."""

import argparse
import ctypes
import json
import os
from pathlib import Path
import select
import signal
import sys
from tempfile import TemporaryDirectory, mkdtemp
import traceback

from desktops import native_output
from runner import Seat, private_runtime, require, scale_units
from smoke import ACTIVE, discover
from trial import cancellation, children, dedicated_login, enter, foreground, owns_console, restore, retire_clients
from workload import desktop_session, measure


def device():
    drm = Path("/sys/class/drm")
    connector, _ = discover(drm)
    port, = (p for p in drm.glob(f"card*-{connector}") if (p / "status").read_text().strip() == "connected")
    card = port.name.split("-", 1)[0]
    render, = (drm / card / "device/drm").glob("renderD*")
    node = Path("/dev/dri") / render.name
    connector, gpu = discover(drm, node)
    return gpu, dict(connector=connector, connector_id=int((port / "connector_id").read_text()),
                     render_node=str(node), card=str(node.parent / card),
                     driver=(drm / card / "device/driver").resolve(strict=True).name)


def worker(root, params, report, gpu):
    try:
        with desktop_session(params, root / "home", root) as (ready, perform):
            settled = None
            if params["name"] == "yambaru":
                env = dict(PATH=os.environ["PATH"], XDG_RUNTIME_DIR=str(root),
                           YAMBARU_SOCKET=str(root / "yambaru.sock"))
                settled = lambda: native_output(env)
            result = measure(params, ready, perform, settled=settled)
        gpu.check(params["connector"])
        result.update(versions=json.loads(os.environ["YAMBARU_VERSIONS"]),
                      model=Path("/sys/class/dmi/id/product_name").read_text().strip()
                      if Path("/sys/class/dmi/id/product_name").is_file() else None)
        with report.open("x") as output:
            json.dump(result, output, indent=2)
            output.write("\n")
    except Exception:
        for path in sorted((root / "home").glob("*.log")):
            with path.open("rb") as log:
                log.seek(max(0, path.stat().st_size - 1800))
                print(path.name, log.read().decode(errors="replace"), file=sys.stderr)
        traceback.print_exc()
        os._exit(1)
    os._exit(0)


def run_one(seat, console, stop, root, params, report, gpu):
    # The supervisor never imports a display client into its event loop. A VT
    # change, cancellation, driver stall or stuck client ends this run, not
    # the original desktop. Only descendants of this private login are reaped.
    inherited = children()
    require(seat.active() == seat.test and owns_console(seat, console), "lost test VT")
    require(not select.select([stop], [], [], 0)[0], "profile cancelled")
    gpu.check(params["connector"])
    print("Starting", params["name"], flush=True)
    pid = os.fork()
    if pid == 0:
        # The parent owns cancellation. A worker must die on SIGTERM even
        # if the compositor or an application is stalled.
        for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
            signal.signal(sig, signal.SIG_DFL)
        worker(root, params, report, gpu)
    try:
        fd = os.pidfd_open(pid)
        try:
            watch = select.poll()
            watch.register(stop, select.POLLIN)
            watch.register(console, select.POLLPRI)
            watch.register(fd, select.POLLIN)
            ready = dict(watch.poll(85_000))
            require(ready, "profile deadline reached")
            require(stop not in ready and console.fileno() not in ready, "profile cancelled or VT changed")
            require(fd in ready and os.waitpid(pid, 0)[1] == 0, f"{params['name']} profile failed")
        finally:
            os.close(fd)
    finally:
        retire_clients(inherited)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("terminal", choices=("tern", "foot"))
    parser.add_argument("rounds", type=int, choices=range(1, 5))
    parser.add_argument("--scale", type=float, required=True)
    parser.add_argument("--width", type=int, required=True)
    parser.add_argument("--height", type=int, required=True)
    parser.add_argument("--refresh-mhz", type=int, required=True)
    args = parser.parse_args()
    require(os.getuid() != 0 and min(args.width, args.height, args.refresh_mhz) > 0, "invalid login or mode")
    args.scale = scale_units(args.scale) / 120
    os.umask(0o077)
    runtime = private_runtime()
    with cancellation() as stop, ACTIVE.open("rb", buffering=0) as console:
        seat = Seat.discover()
        with seat.claim():
            dedicated_login(runtime)
            require(int(seat.desktop.vt) <= 12 and int(seat.test.vt) <= 12, "use tty1 through tty12")
            require(seat.active() == seat.desktop and foreground(console) == "tty" + seat.desktop.vt,
                    "original login is not active")
            require(ctypes.CDLL(None).prctl(36, 1, 0, 0, 0) == 0, "cannot supervise descendants")
            gpu, card = device()
            destination = Path(mkdtemp(prefix="yambaru-profile-", dir=runtime))
            print("Reports:", destination, flush=True)
            try:
                if not enter(seat, console, stop):
                    return
                for name in ("yambaru", "niri", "hyprland"):
                    params = dict(vars(args), **card, name=name, guest=False, observer="native-primary")
                    with TemporaryDirectory(prefix="p", dir=runtime) as temp:
                        run_one(seat, console, stop, Path(temp), params, destination / f"{name}.json", gpu)
                print("All three profiles complete.", flush=True)
            finally:
                restore(seat, console)


if __name__ == "__main__":
    main()
