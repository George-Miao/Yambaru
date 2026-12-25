"""Offline safety checks. No PAM session, VT activation, or native compositor."""

import os
from pathlib import Path
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unittest

import runner


class SeatTests(unittest.TestCase):
    def setUp(self):
        local = dict(User=str(os.getuid()), Seat="seat0", Remote="no", Class="user")
        self.desktop = dict(local, Id="3", Leader="42", VTNr="1", TTY="tty1", Type="wayland",
                            State="active", Active="yes", LockedHint="no")
        self.test = dict(local, Id="7", Leader="81", VTNr="8", TTY="tty8", Type="tty",
                         State="online", Active="no")
        self.seat = runner.Seat.pair(runner.Login.read(self.test, console=True), [self.desktop])

    def test_busy_ends_with_trial_not_with_thread_exit(self):
        checking = threading.Event()
        refuse = threading.Event()
        received = threading.Event()
        desktop = {**self.desktop, "LockedHint": "yes"}
        console = self.test

        class LockedDesktop(runner.Seat):
            def active(self, deadline):
                checking.set()
                refuse.wait(timeout=3)
                return self.validate(console, desktop)

        class Peer(socket.socket):
            def recv(self, size):
                command = super().recv(size)
                if self.number == 3:
                    received.set()
                return command

            def close(self):
                super().close()
                if self.number == 1:
                    # Hold the first worker past its actual terminal reply until
                    # the server reads the next sequential request.
                    received.wait(timeout=3)

        class Connections:
            number = 0

            def accept(self):
                client, address = server.accept()
                peer = Peer(fileno=client.detach())
                self.number += 1
                peer.number = self.number
                return peer, address

        def request():
            peer = socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET)
            peer.settimeout(2)
            peer.connect(str(path))
            peer.send(b"run")
            return peer

        stopping = threading.Event()
        seat = LockedDesktop(self.seat.test, self.seat.desktop)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "control"
            with runner.endpoint(path, lambda: None) as server:
                thread = threading.Thread(target=runner.serve, args=(Connections(), seat, stopping, ()))
                thread.start()
                try:
                    with request() as first:
                        self.assertTrue(checking.wait(timeout=2))
                        with request() as overlap:
                            self.assertEqual(overlap.recv(256), b"busy")
                        refuse.set()
                        refusal = first.recv(256)
                        self.assertIn(b"locked", refusal)
                    with request() as following:
                        self.assertEqual(following.recv(256), refusal)
                finally:
                    refuse.set()
                    received.set()
                    stopping.set()
                    thread.join(timeout=2)
                self.assertFalse(thread.is_alive())

    def test_alternate_console_and_x11_desktop_need_distinct_unambiguous_vts(self):
        self.test.update(Class="user-early", VTNr="4", TTY="tty4")
        self.desktop.update(VTNr="7", TTY="", Type="x11")
        console = runner.Login.read(self.test, console=True)
        seat = runner.Seat.pair(console, [self.desktop])
        self.assertEqual(seat.validate(self.test, self.desktop), seat.desktop)
        with self.assertRaises(RuntimeError):
            runner.Seat.pair(console, [self.desktop, {**self.desktop, "Id": "8"}])
        with self.assertRaises(RuntimeError):
            runner.Seat.pair(console, [{**self.desktop, "VTNr": "4"}])
        with self.assertRaises(RuntimeError):
            runner.Login.read({**self.test, "Class": "manager"}, console=True)

    def test_desktop_must_be_original_local_active_wayland_login(self):
        self.assertEqual(self.seat.validate(self.test, self.desktop), self.seat.desktop)
        for field, value in dict(Id="4", Leader="43", User="-1", Seat="seat1", Remote="yes",
                                 Active="no", Type="tty", VTNr="2", TTY="tty2", Class="greeter",
                                 State="closing", LockedHint="yes").items():
            with self.subTest(field=field), self.assertRaises(RuntimeError):
                self.seat.validate(self.test, {**self.desktop, field: value})
        del self.desktop["LockedHint"]
        with self.assertRaises(RuntimeError):
            self.seat.validate(self.test, self.desktop)

    def test_stale_active_console_rows_cannot_reclaim_another_users_seat(self):
        self.desktop.update(State="online", Active="no")
        self.test.update(State="active", Active="yes")

        source = self.seat.validate(self.test, self.desktop, returning=True)
        self.assertEqual(self.seat.activation(source, "7"), self.seat.desktop)
        with self.assertRaisesRegex(RuntimeError, "active seat changed"):
            self.seat.activation(source, "301")
        with self.assertRaisesRegex(RuntimeError, "active seat changed"):
            self.seat.activation(self.seat.desktop, "301")

    def test_lock_does_not_prevent_safe_return_but_losing_the_console_does(self):
        self.desktop.update(State="online", Active="no", LockedHint="yes")
        self.test.update(State="active", Active="yes")
        with self.assertRaises(RuntimeError):
            self.seat.validate(self.test, self.desktop)
        self.assertEqual(self.seat.validate(self.test, self.desktop, returning=True), self.seat.test)
        for change in [dict(Id="8"), dict(Active="no"), dict(State="online"),
                       dict(User="-1"), dict(TTY="pts/8")]:
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                self.seat.validate({**self.test, **change}, self.desktop, returning=True)


class ControlTests(unittest.TestCase):
    def test_virtual_mode_is_fixed_at_arm(self):
        self.assertEqual(runner.parse(["arm", "--vkms"]), ("arm", ("--vkms",)))
        self.assertEqual(runner.parse(["arm", "--vkms", "--require-pad"]),
                         ("arm", ("--require-pad", "--vkms")))
        for args in (["run", "--vkms"], ["stop", "--vkms"], ["run", "--require-pad"],
                     ["arm", "--vkms", "--vkms"], ["arm", "--vkms", "--drm-driver", "xe"]):
            with self.subTest(args=args), self.assertRaises(RuntimeError):
                runner.parse(args)

    def test_no_socket_takeover_or_deleting_replacement(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "control"
            with runner.endpoint(path, lambda: None):
                self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
                def rejected():
                    self.fail("duplicate arm reached console activation")
                with self.assertRaises(OSError), runner.endpoint(path, rejected):
                    self.fail("a second operator claimed the same endpoint")
                path.unlink()
                path.write_text("replacement")
            self.assertEqual(path.read_text(), "replacement")

    def test_bad_or_silent_peer_cannot_prevent_stop(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "control"
            stopping = threading.Event()
            with runner.endpoint(path, lambda: None) as server:
                thread = threading.Thread(target=runner.serve, args=(server, None, stopping, ()))
                thread.start()
                try:
                    for command, response in [(b"run /tmp/path", b"invalid request"),
                                              (b"run --vkms", b"invalid request"),
                                              (b"stop --vkms", b"invalid request"),
                                              (b"stop\x00", b"invalid request"),
                                              (b"", b""), (b"stop", b"ok\nstopped")]:
                        with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as peer:
                            peer.settimeout(2)
                            peer.connect(str(path))
                            if command:
                                peer.send(command)
                            self.assertEqual(peer.recv(256), response)
                finally:
                    stopping.set()
                    thread.join(timeout=2)
                self.assertFalse(thread.is_alive())
            self.assertFalse(path.exists())

    def test_timeout_does_not_grant_an_extra_grace_period(self):
        peer, caller = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
        with peer, caller, subprocess.Popen(
            [sys.executable, "-I", "-B", "-c",
             "import signal; signal.signal(signal.SIGTERM, signal.SIG_IGN); "
             "print('waiting', flush=True); signal.pause()"],
            process_group=0, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
        ) as child:
            try:
                self.assertEqual(child.stdout.readline(), b"waiting\n")
                deadline = time.monotonic() + 0.5
                with self.assertRaisesRegex(RuntimeError, "timed out"):
                    runner.monitor(child, peer, threading.Event(), deadline, None)
                self.assertLess(time.monotonic(), deadline)
                self.assertEqual(child.returncode, -9)
            finally:
                child.kill()

    def test_success_returns_output_without_waiting_for_termination_grace(self):
        peer, caller = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
        with peer, caller, subprocess.Popen(
            [sys.executable, "-I", "-B", "-c", "print('done')"],
            process_group=0, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
        ) as child:
            start = time.monotonic()
            result = runner.monitor(child, peer, threading.Event(), start + runner.LIMIT, None)
            self.assertEqual(result, b"done\n")
            self.assertLess(time.monotonic() - start, runner.GRACE)

    def test_abandoned_or_expired_trial_reaps_the_child(self):
        for cause in ("requester gone", "timed out", "cancelled"):
            with self.subTest(cause=cause):
                peer, caller = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
                with peer, caller:
                    stopping = threading.Event()
                    if cause == "cancelled":
                        stopping.set()
                    if cause == "requester gone":
                        caller.close()
                    child = subprocess.Popen(
                        [sys.executable, "-I", "-B", "-c", "import signal; signal.pause()"],
                        process_group=0, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                    )
                    try:
                        with self.assertRaisesRegex(RuntimeError, cause):
                            deadline = time.monotonic() + runner.GRACE + runner.REAP + 0.1
                            runner.monitor(child, peer, stopping, deadline, None)
                        self.assertLess(child.returncode, 0)
                        with self.assertRaises(ProcessLookupError):
                            os.killpg(child.pid, 0)
                    finally:
                        child.kill()
                        child.wait()
