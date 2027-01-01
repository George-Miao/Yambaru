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
import trial


DESKTOP_LINE = b"PASS desktop: workspace and focused foot presented across reloads.\n"
DESKTOP_REPORT = b"SKIP no pad\n" + DESKTOP_LINE + b"No physical gestures tested.\n"


class SeatTests(unittest.TestCase):
    def setUp(self):
        local = dict(User=str(os.getuid()), Seat="seat0", Remote="no", Class="user")
        self.desktop = dict(local, Id="3", Leader="42", VTNr="1", TTY="tty1", Type="wayland",
                            State="active", Active="yes", LockedHint="no")
        self.test = dict(local, Id="7", Leader="81", VTNr="8", TTY="tty8", Type="tty",
                         State="online", Active="no")
        self.seat = runner.Seat.pair(runner.Login.read(self.test, console=True), [self.desktop])

    def test_only_one_operator_owns_a_login_until_release(self):
        def claim():
            test = runner.Login.read({**self.test, "Leader": str(os.getpid())}, console=True)
            return runner.Seat.pair(test, [self.desktop]).claim()

        with claim():
            with self.assertRaisesRegex(RuntimeError, "already owns"):
                with claim():
                    self.fail("second operator admitted")
        with claim():
            with self.assertRaises(RuntimeError):
                with claim():
                    self.fail("new owner not protected")

    def test_busy_ends_with_trial_not_with_thread_exit(self):
        self.exercise_worker(())
        self.exercise_worker(("--desktop",))

    def exercise_worker(self, flags):
        checking = threading.Event()
        refuse = threading.Event()
        received = threading.Event()
        desktop = {**self.desktop, "LockedHint": "yes"}
        console = self.test
        admissions = []

        class LockedDesktop(runner.Seat):
            def active(self, deadline):
                admissions.append(deadline)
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

        def request(command=b"run"):
            peer = socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET)
            peer.settimeout(2)
            peer.connect(str(path))
            peer.send(command)
            return peer

        stopping = threading.Event()
        seat = LockedDesktop(self.seat.test, self.seat.desktop)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "control"
            with runner.endpoint(path, lambda: None) as server:
                thread = threading.Thread(target=runner.serve, args=(Connections(), seat, stopping, flags))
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
                    checking.clear()
                    refuse.clear()
                    admissions.clear()
                    if not flags:
                        with request(b"desktop-verify") as denied:
                            self.assertEqual(denied.recv(256), b"desktop-verify requires arm --desktop")
                        self.assertEqual(admissions, [])
                    with request(b"desktop-verify" if flags else b"verify") as pair:
                        self.assertTrue(checking.wait(timeout=2))
                        for command in (b"run", b"verify", b"desktop-verify"):
                            with request(command) as overlap:
                                self.assertEqual(overlap.recv(256), b"busy")
                        refuse.set()
                        error = pair.recv(256)
                        self.assertEqual(error, b"error: Trial 1/2: desktop locked or lock state unknown")
                        self.assertEqual(len(admissions), 1)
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

    def test_cancel_after_kernel_handoff_waits_for_logind_before_return(self):
        # Replay the old and new seat reports with the kernel already on
        # tty8. Cancellation is readable before the first stale reply.
        published = self.test, self.desktop
        reports = iter([published, ({**self.test, "Active": "yes", "State": "active"},
                                    {**self.desktop, "Active": "no", "State": "online"})])

        class Handoff(runner.Seat):
            def selected(self, deadline):
                nonlocal published
                published = next(reports)
                return self.active(deadline).id

            def active(self, deadline, *, returning=False):
                return self.validate(*published, returning=returning)

        seat = Handoff(self.seat.test, self.seat.desktop)
        reader, writer = socket.socketpair()
        with reader, writer, tempfile.TemporaryFile() as console:
            console.write(b"tty8\n")
            console.flush()
            writer.sendall(b"x")
            self.assertFalse(trial.enter(seat, console, reader.fileno()))
            self.assertEqual(seat.active(None, returning=True), seat.test)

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
    def test_cadence_scale_is_console_only(self):
        self.assertEqual(runner.parse(["cadence"]), ("cadence", ()))
        self.assertEqual(runner.parse(["arm", "--cadence"]), ("arm", ("--cadence", "120")))
        self.assertEqual(runner.parse(["arm", "--cadence", "--scale", "1.7", "--vkms"]),
                         ("arm", ("--cadence", "204", "--vkms")))
        for value in ("nan", "inf", "-inf", "0", "3.01", "1.701", "/tmp/path"):
            with self.subTest(value=value), self.assertRaises(RuntimeError):
                runner.parse(["arm", "--cadence", "--scale", value])
        for args in (["cadence", "--scale", "1.7"], ["cadence", "/tmp/client"],
                     ["arm", "--scale", "1.7"], ["run", "--cadence"],
                     ["arm", "--cadence", "--desktop"], ["arm", "--desktop", "--cadence"],
                     ["arm", "--cadence", "--require-pad"], ["arm", "--cadence", "--scale"]):
            with self.subTest(args=args), self.assertRaises(RuntimeError):
                runner.parse(args)

    def test_only_console_can_fix_a_physical_render_node_for_cadence(self):
        node = "/dev/dri/renderD129"
        arm = ["arm", "--cadence"]
        dma = ["--dmabuf", node]
        self.assertEqual(runner.parse(arm + dma), ("arm", ("--cadence", "120", *dma)))
        self.assertEqual(runner.parse(arm + ["--scale", "1.7"] + dma),
                         ("arm", ("--cadence", "204", *dma)))
        for args in (["arm"] + dma, ["cadence"] + dma, ["run"] + dma, arm + ["--dmabuf"],
                     arm + dma + dma, arm + ["--vkms"] + dma, arm + dma + ["--vkms"],
                     arm + dma + ["--scale", "1.7"], arm + ["--desktop"] + dma):
            with self.subTest(args=args), self.assertRaises(RuntimeError):
                runner.parse(args)
        for path in ("", "renderD128", "/dev/dri/card0", "/dev/dri/renderD", "/dev/dri/renderD-1",
                     "/dev/dri/renderD１２８", node + "\n", node + "/../card0", node + "/", "/tmp" + node):
            with self.subTest(path=path), self.assertRaises(RuntimeError):
                runner.parse(arm + ["--dmabuf", path])

    def test_only_matching_requests_reach_admission(self):
        class Refuse:
            def active(self, deadline):
                raise RuntimeError("admission")

        for flags in ((), ("--desktop",), ("--cadence", "204"),
                      ("--cadence", "204", "--dmabuf", "/dev/dri/renderD128")):
            with self.subTest(flags=flags), tempfile.TemporaryDirectory() as directory:
                path = Path(directory) / "control"
                stopping = threading.Event()
                with runner.endpoint(path, lambda: None) as server:
                    thread = threading.Thread(target=runner.serve, args=(server, Refuse(), stopping, flags))
                    thread.start()
                    try:
                        commands = {b"cadence --scale 1.7": b"invalid request",
                                    b"cadence --dmabuf /dev/dri/renderD129": b"invalid request",
                                    b"cadence /tmp/client": b"invalid request",
                                    b"cadence": b"cadence requires arm --cadence"}
                        if "--cadence" in flags:
                            commands[b"cadence"] = b"error: admission"
                            for opcode in (b"run", b"verify", b"desktop-verify"):
                                commands[opcode] = b"armed for cadence only"
                        commands[b"stop"] = b"ok\nstopped"
                        for opcode, expected in commands.items():
                            with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as peer:
                                peer.settimeout(2)
                                peer.connect(str(path))
                                peer.send(opcode)
                                self.assertEqual(peer.recv(256), expected)
                    finally:
                        stopping.set()
                        thread.join(timeout=2)
                    self.assertFalse(thread.is_alive())

    def test_cadence_requires_its_own_report_without_fallback(self):
        valid = b"small: fps=20.000\nfull: fps=18.000\nPASS cadence: small and full presented.\n"
        for response in (b"invalid request", b"ok\n" + DESKTOP_REPORT, b"ok\n" + valid):
            peer, caller = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
            with self.subTest(response=response), peer, caller:
                peer.send(response)
                if response.endswith(valid):
                    self.assertEqual(runner.request(caller, "cadence"), valid.decode().rstrip())
                else:
                    with self.assertRaises(RuntimeError):
                        runner.request(caller, "cadence")
                self.assertEqual(peer.recv(32), b"cadence")
                peer.setblocking(False)
                with self.assertRaises(BlockingIOError):
                    peer.recv(32)

    def test_virtual_mode_is_fixed_at_arm(self):
        self.assertEqual(runner.parse(["arm", "--vkms"]), ("arm", ("--vkms",)))
        self.assertEqual(runner.parse(["arm", "--vkms", "--require-pad"]),
                         ("arm", ("--require-pad", "--vkms")))
        self.assertEqual(runner.parse(["verify"]), ("verify", ()))
        for args in (["run", "--vkms"], ["stop", "--vkms"], ["run", "--require-pad"],
                     ["verify", "--require-pad"], ["verify", "--vkms"], ["verify", "2"],
                     ["arm", "--vkms", "--vkms"], ["arm", "--vkms", "--drm-driver", "xe"]):
            with self.subTest(args=args), self.assertRaises(RuntimeError):
                runner.parse(args)

    def test_only_arm_can_select_the_fixed_desktop_trial(self):
        self.assertEqual(runner.parse(["arm"]), ("arm", ()))
        self.assertEqual(runner.parse(["arm", "--desktop"]), ("arm", ("--desktop",)))
        self.assertEqual(runner.parse(["desktop-verify"]), ("desktop-verify", ()))
        self.assertEqual(runner.parse(["arm", "--vkms", "--desktop", "--require-pad"]),
                         ("arm", ("--desktop", "--require-pad", "--vkms")))
        for args in (["run", "--desktop"], ["verify", "--desktop"], ["stop", "--desktop"],
                     ["desktop-verify", "--desktop"], ["desktop-verify", "--require-pad"],
                     ["desktop-verify", "--vkms"], ["desktop-verify", "2"], ["verify-desktop"],
                     ["arm", "--desktop", "--desktop"], ["arm", "--desktop=/tmp/client"],
                     ["arm", "--desktop", "--config", "/tmp/profile"]):
            with self.subTest(args=args), self.assertRaises(RuntimeError):
                runner.parse(args)

    def test_restoring_the_desktop_is_not_desktop_trial_evidence(self):
        legacy = b"PASS vkms Virtual-1 800x600@60Hz SDR XR24 frames=[1, 3, 4]; foot focused.\n"
        pair = runner.PAIR.pack(len(legacy), len(legacy)) + legacy + legacy
        for action, packet in (("run", legacy), ("verify", pair)):
            peer, caller = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
            with self.subTest(action=action), peer, caller:
                peer.send(b"ok\n" + packet)
                report = runner.request(caller, action)
                self.assertEqual(peer.recv(32), action.encode())
                self.assertNotIn("PASS desktop:", report)
                if action == "verify":
                    self.assertIn("desktop restored after each.", report)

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
                    guarded = b"desktop-verify"
                    malformed = [guarded[:n] for n in range(1, len(guarded))]
                    malformed.extend(guarded + suffix for suffix in
                                     (b"\x00", b"\n", b" --desktop", b"x" * 8192))
                    for command in malformed:
                        with self.subTest(command=command[:24]), socket.socket(
                                socket.AF_UNIX, socket.SOCK_SEQPACKET) as peer:
                            peer.settimeout(2)
                            peer.connect(str(path))
                            peer.send(command)
                            self.assertEqual(peer.recv(256), b"invalid request")
                    for command, response in [(b"run /tmp/path", b"invalid request"),
                                              (b"run --vkms", b"invalid request"),
                                              (b"run --desktop", b"invalid request"),
                                              (b"verify --desktop", b"invalid request"),
                                              (b"stop --desktop", b"invalid request"),
                                              (b"desktop", b"invalid request"),
                                              (b"stop --vkms", b"invalid request"),
                                              (b"stop\x00", b"invalid request"),
                                              (b"verif", b"invalid request"),
                                              (b"verify\x00", b"invalid request"),
                                              (b"verify --vkms", b"invalid request"),
                                              (b"verify" + b"x" * 8192, b"invalid request"),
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

    def test_old_runner_refuses_verify_without_a_fallback(self):
        peer, caller = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
        with peer, caller:
            peer.send(b"invalid request")
            with self.assertRaisesRegex(RuntimeError, "re-arming"):
                runner.request(caller, "verify")
            self.assertEqual(peer.recv(5), b"verif")
            peer.setblocking(False)
            with self.assertRaises(BlockingIOError):
                peer.recv(32)

    def test_guard_never_falls_back_on_a_basic_or_old_runner(self):
        for denial in (b"invalid request", b"desktop-verify requires arm --desktop"):
            peer, caller = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
            with self.subTest(denial=denial), peer, caller:
                peer.send(denial)
                with self.assertRaisesRegex(RuntimeError, "^" + denial.decode() + "$"):
                    runner.request(caller, "desktop-verify")
                self.assertEqual(peer.recv(32), b"desktop-verify")
                peer.setblocking(False)
                with self.assertRaises(BlockingIOError):
                    peer.recv(32)

    def test_guard_requires_one_exact_line_in_each_report_before_continuing(self):
        for bad in (b"PASS two trials; desktop restored after each.\n", DESKTOP_LINE * 2,
                    b"prefix " + DESKTOP_LINE, DESKTOP_LINE[:-1] + b" \n",
                    DESKTOP_LINE[:-1] + b"\x00\n", DESKTOP_LINE[:-2] + b"\n"):
            for number in (1, 2):
                with self.subTest(bad=bad, number=number):
                    left, right = ((bad, DESKTOP_REPORT) if number == 1 else (DESKTOP_REPORT, bad))
                    reports = iter((left, right))
                    with self.assertRaisesRegex(RuntimeError, f"Trial {number}/2: expected exactly one"):
                        runner.verify_pair(reports.__next__, desktop=True)
                    self.assertEqual(list(reports), [right] if number == 1 else [])

                    # Even a success frame from a peer cannot bypass the client guard.
                    peer, caller = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
                    with peer, caller:
                        peer.send(b"ok\n" + runner.PAIR.pack(len(left), len(right)) + left + right)
                        with self.assertRaisesRegex(RuntimeError, "expected exactly one"):
                            runner.request(caller, "desktop-verify")

    def test_guard_preserves_verified_pair_framing_without_requiring_a_pad(self):
        reports = (b"first\n" + DESKTOP_REPORT, b"second\n" + DESKTOP_REPORT)
        expected = ("Trial 1/2\n" + reports[0].decode() + "Trial 2/2\n" + reports[1].decode()
                    + "PASS two trials; desktop restored after each.")
        for action in ("verify", "desktop-verify"):
            packet = runner.verify_pair(iter(reports).__next__, desktop=action == "desktop-verify")
            peer, caller = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
            with self.subTest(action=action), peer, caller:
                peer.send(b"ok\n" + packet)
                self.assertEqual(runner.request(caller, action), expected)
                self.assertEqual(peer.recv(32), action.encode())

    def test_verify_requires_two_complete_bounded_reports(self):
        def verify(packet):
            peer, caller = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
            with peer, caller:
                peer.send(b"ok\n" + packet)
                result = runner.request(caller, "verify")
                self.assertEqual(peer.recv(32), b"verify")
                return result

        size = runner.OUTPUT
        left = b"a" * size
        right = b"b" * (size - 1) + b"\n"
        full = runner.PAIR.pack(size, size) + left + right
        self.assertEqual(verify(full),
                         f"Trial 1/2\n{left.decode()}\nTrial 2/2\n{right.decode()}"
                         "PASS two trials; desktop restored after each.")
        for bad in (b"", b"one single report", full[:-1], full + b"x",
                    runner.PAIR.pack(size, 0) + left,
                    runner.PAIR.pack(1, 1) + b"x\n",
                    runner.PAIR.pack(size + 1, size - 1) + left + right):
            with self.subTest(length=len(bad)), self.assertRaises(RuntimeError):
                verify(bad)

    def test_abandoned_verify_never_reaches_seat_admission(self):
        for cause in ("requester gone", "extra data", "cancelled"):
            with self.subTest(cause=cause):
                peer, caller = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
                with peer, caller:
                    stopping = threading.Event()
                    if cause == "cancelled":
                        stopping.set()
                    elif cause == "extra data":
                        caller.send(b"run")
                    else:
                        caller.close()
                    with self.assertRaisesRegex(RuntimeError, cause):
                        runner.trial(peer, stopping, None, (), verify=True)

    def test_guard_cancelled_before_admission_retires_without_a_switch(self):
        for cause in ("requester gone", "extra data", "cancelled"):
            peer, caller = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
            with self.subTest(cause=cause), peer, caller:
                stopping = threading.Event()
                retired = threading.Event()
                if cause == "cancelled":
                    stopping.set()
                    reason = b"trial cancelled"
                else:
                    reason = b"requester gone or sent extra data"
                    if cause == "extra data":
                        caller.send(b"verify")
                    else:
                        caller.shutdown(socket.SHUT_WR)
                # A final close with unread input can reset the malformed client.
                # Observe the rejection before teardown only for that case.
                with peer.dup() if cause == "extra data" else peer as worker:
                    runner.serve_trial(worker, stopping, None, ("--desktop",), retired, b"desktop-verify")
                    self.assertTrue(retired.is_set())
                    caller.settimeout(2)
                    self.assertEqual(caller.recv(256), b"error: Trial 1/2: " + reason)
                    if cause == "extra data":
                        peer.settimeout(2)
                        self.assertEqual(peer.recv(256), b"verify")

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
