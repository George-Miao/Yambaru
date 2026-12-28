"""Pilot's tty launcher. Keep the compositor PID and tty across exec."""

import os
import socket
import subprocess
import sys

from session import DISPLAY, RUNTIME


def command(server):
    return [*sys.argv[1:], "--input-method-fd", str(server.fileno())]


def reject_closed_peer():
    server, peer = socket.socketpair()
    peer.close()
    with server:
        result = subprocess.run(command(server), pass_fds=(server.fileno(),),
                                capture_output=True, text=True, timeout=5)
    print(result.stdout, result.stderr)
    assert result.returncode > 0
    assert any(line.startswith("yambaru: --input-method-fd: ") and "peer closed" in line
               for line in result.stderr.splitlines()), result.stderr
    assert not (RUNTIME / DISPLAY).exists() and not (RUNTIME / "yambaru.sock").exists()


def main():
    assert os.getuid() == 1000 and os.ttyname(0) == "/dev/tty1"
    reject_closed_peer()
    server, peer = socket.socketpair()
    env = dict(os.environ, WAYLAND_SOCKET=str(peer.fileno()))
    del env["WAYLAND_DISPLAY"]
    # Only the provider inherits this peer. Its stdin is a pilot-private FIFO
    # opened read/write so startup doesn't depend on the controller opening it.
    control = RUNTIME / "provider.in"
    os.mkfifo(control, 0o600)
    stdin = os.open(control, os.O_RDWR)
    with peer, (RUNTIME / "provider.jsonl").open("x") as output:
        subprocess.Popen(["yambaru-native-clients", "--provider"], env=env,
                         pass_fds=(peer.fileno(),), stdin=stdin, stdout=output)
    os.close(stdin)
    server.set_inheritable(True)
    os.execv(sys.argv[1], command(server))


if __name__ == "__main__":
    main()
