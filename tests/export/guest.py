"""Run as the unprivileged tty owner. Only the VM driver can unplug VKMS."""

import json
import os
import signal
import stat
import sys
from contextlib import contextmanager
from pathlib import Path
from subprocess import PIPE, STDOUT, Popen, check_output, run
from time import monotonic, sleep

from PIL import Image


RUNTIME = Path(os.environ["XDG_RUNTIME_DIR"])
CONFIG = RUNTIME / "export.toml"
CLIENT, PATCHES, CONNECTOR = sys.argv[1:]
SAVED = "yambaru: SDR export saved: "
FAILED = "yambaru: SDR export failed: "


def configure(name, level):
    # Neutral values in linear working light: full white or sRGB code 128.
    # Ignore animation time so a different frame cannot change the comparison.
    shader = RUNTIME / f"{name}.wgsl"
    shader.write_text(f"""
        fn effect(backdrop: vec4<f32>, seconds: f32, progress: f32, white: f32) -> vec4<f32> {{
            return vec4<f32>(vec3<f32>(white * {level}), 1.0);
        }}
    """)
    CONFIG.write_text(f"""
        version = 1
        [outputs."{CONNECTOR}"]
        mode = "hdr"
        white_nits = 203
        [scene]
        private_apps = ["secret"]
        effect = "{shader}"
    """)


def until(process, ready):
    deadline = monotonic() + 12
    while process.poll() is None:
        value = ready()
        if value:
            return value
        if monotonic() >= deadline:
            raise TimeoutError(process.args)
        sleep(0.01)
    raise ChildProcessError((process.args, process.returncode))


def attached():
    state = json.loads(check_output(["yam", "snapshot"], timeout=3))["native"]
    assert state["active"], state
    if not state["outputs"]:
        return False
    head, = state["outputs"]
    assert head["driver"] == "vkms" and head["connector"] == CONNECTOR, head
    assert (head["width"], head["height"], head["scale"]) == (1280, 720, 1), head
    return head


@contextmanager
def launch(log, args, env=None, stderr=STDOUT):
    with log.open("w") as stream, Popen(args, stdin=PIPE, stdout=stream, stderr=stderr, env=env) as child:
        try:
            yield child
            assert child.wait(timeout=8) == 0
        except BaseException:
            child.kill()
            print(log.read_text())
            raise


def file_state(path):
    info = path.lstat()
    assert stat.S_ISREG(info.st_mode) and stat.S_IMODE(info.st_mode) == 0o600, info
    assert info.st_uid == os.getuid() and info.st_nlink == 1, info
    return info.st_ino, info.st_mtime_ns, path.read_bytes()


@contextmanager
def capture(path):
    with Image.open(path) as image:
        assert image.format == "PNG" and image.mode == "RGBA", image
        assert image.size == (1280, 720) and image.info["srgb"] in range(4)
        assert image.getextrema()[3] == (255, 255)
        yield image


def check_image(path, scene):
    with capture(path) as image:
        # Same input in the middle and right windows. The two public patches
        # bracket the secret one, so clipping away the scene cannot pass.
        white, gray, black = (243, 246), (121, 124), (0, 1)
        expected = (white, black, gray) if scene == 1 else (gray, black, white)
        for x, (low, high) in zip((64, 192, 320), expected):
            # The default 13px cross is centered on (32, 32).
            patch = image.crop((x - 32, 48, x + 32, 112))
            for channel in patch.getextrema()[:3]:
                assert low <= channel[0] <= channel[1] <= high, (scene, x, channel)
        # Off-cursor, inside the panel. The rejected reload must retain full
        # white; the accepted replacement must draw mid-gray.
        low, high = white if scene == 1 else gray
        for channel in image.crop((720, 360, 784, 424)).getextrema()[:3]:
            assert low <= channel[0] <= channel[1] <= high, (scene, channel)
        print(f"scene {scene}: private black, public patches and panel verified in {path.name}")


@contextmanager
def exports(armed):
    args = ["yambaru", "--native", "--drm-driver", "vkms", "--config", CONFIG]
    if armed:
        args.extend(["--export-sdr", CONNECTOR])
    log = RUNTIME / "daemon.log"
    files = {}
    replies = []

    def outcomes():
        return [line.rstrip() for line in log.read_text().splitlines(keepends=True)
                if line.startswith((SAVED, FAILED)) and line.endswith("\n")]

    def unchanged():
        actual = {p: file_state(p) for p in RUNTIME.glob("*.png")}
        assert actual == files, (list(actual), list(files))
        assert outcomes() == replies, outcomes()

    def request(*, reject=False):
        unchanged()
        daemon.send_signal(signal.SIGUSR1)
        until(daemon, lambda: len(outcomes()) > len(replies))
        result = outcomes()[len(replies)]
        replies.append(result)
        if reject:
            assert result.startswith(FAILED), result
            print(result)
        else:
            assert result.startswith(SAVED), result
            path = Path(result.removeprefix(SAVED))
            assert path.parent == RUNTIME and path.match("yambaru-sdr-*.png"), path
            assert path not in files, path
            files[path] = file_state(path)
        unchanged()
        if not reject:
            return path

    with launch(log, args) as daemon:
        until(daemon, lambda: "WAYLAND_DISPLAY=yambaru-0 driver=" in log.read_text())
        until(daemon, lambda: (head := attached()) and head["presented_frame"] is not None)
        yield daemon, request, unchanged
        daemon.terminate()
    unchanged()
    output = log.read_text()
    assert 'Inserted device layer "VK_LAYER_KHRONOS_validation"' in output
    for diagnostic in ("VUID-", "Validation Error", "SYNC-HAZARD", "ERROR: [Loader"):
        assert diagnostic not in output, diagnostic
    print(f"armed={armed}: {len(files)} owner-only exports, {len(replies)} responses")


def exercise(armed):
    log = RUNTIME / "daemon.log"
    client_log = RUNTIME / "client.log"

    def reload(name, level, expected):
        configure(name, level)
        before = log.stat().st_size
        daemon.send_signal(signal.SIGHUP)
        until(daemon, lambda: expected in log.read_bytes()[before:])
        print(expected.decode())

    configure("initial", "1.0")
    with exports(armed) as (daemon, request, unchanged):
        cmd = [CLIENT, "--ignored", "--exact", "scene", "--nocapture", "--test-threads=1"]
        with launch(client_log, cmd) as client:
            until(client, lambda: "scene 1 presented" in client_log.read_text())
            unchanged()
            if armed:
                reload("invalid", "undefined", b"yambaru: config reload rejected:")
                check_image(request(), 1)
            else:
                daemon.send_signal(signal.SIGUSR1)
            client.stdin.write(b"next\n")
            client.stdin.flush()
            until(client, lambda: "scene 2 presented" in client_log.read_text())
            unchanged()
            if armed:
                reload("replacement", "0.21404114", b"yambaru: config reload accepted")
                # Exercise a real write failure, not a second successful
                # export followed by deletion or reuse of the old image.
                RUNTIME.chmod(0o500)
                try:
                    request(reject=True)
                finally:
                    RUNTIME.chmod(0o700)
                check_image(request(), 2)
                (RUNTIME / "detach").touch(exist_ok=False)
                until(daemon, lambda: not attached())
                request(reject=True)
            client.stdin.write(b"quit\n")
            client.stdin.flush()
        assert "1 passed; 0 failed; 0 ignored" in client_log.read_text()


def patch_samples(path, state):
    # Interior tiles span complete dither periods, clear of the default cursor.
    # These are mapped SDR codes, not measurements of an HDR signal.
    with capture(path) as image:
        def neutral(x, target):
            patch = image.crop((x - 4, 48, x + 4, 80))
            extrema = patch.getextrema()[:3]
            low = min(channel[0] for channel in extrema)
            high = max(channel[1] for channel in extrema)
            assert high - low <= 1 and target - 1 <= low <= high <= target + 1, (x, extrema)
            return low, high

        white = neutral(64, 0 if state == "closed" else 245)
        # XR30 PQ 0/520/594/616/636/668/712/769 through the SDR shoulder.
        # The brightest steps can coincide after 8-bit quantization.
        targets = [0, 179, 244, 252, 253, 254, 255, 255] if state == "mixed" else [0] * 8
        ramp = [neutral(136 + 16 * n, value) for n, value in enumerate(targets)]
        assert all(a[0] <= b[0] and a[1] <= b[1] for a, b in zip(ramp, ramp[1:])), ramp
        print(f"patches: {state} editor={white} ramp={ramp}")
        return white


def patches():
    # The workload must use its explicit socket, never an inherited connection.
    command = [PATCHES, "--socket", RUNTIME / "yambaru-0"]
    env = os.environ.copy()
    for key in ("WAYLAND_SOCKET", "WAYLAND_DISPLAY", "YAMBARU_RENDER_VKMS"):
        env.pop(key, None)
    log = RUNTIME / "patches.log"
    with launch(log, ["yambaru", "--native", "--drm-driver", "vkms"], env) as pixman:
        until(pixman, lambda: "WAYLAND_DISPLAY=yambaru-0 driver=" in log.read_text())
        until(pixman, lambda: (head := attached()) and head["presented_frame"] is not None)
        denied = run(command, env=env, capture_output=True, input=b"", timeout=8)
        assert denied.returncode > 0 and b"PQ patches unavailable" in denied.stderr, denied
        assert b"READY" not in denied.stdout
        pixman.terminate()
    print("patches: refused unsupported color management")

    CONFIG.write_text(f"""
        version = 1
        [outputs."{CONNECTOR}"]
        mode = "hdr"
        white_nits = 203
    """)
    frames = []
    whites = []
    with exports(True) as (_, request, _):
        # Read only stdout as the transition protocol. Keep presentation
        # receipts on stderr in the guest transcript.
        with launch(log, command, env, stderr=None) as client:
            for state, step in [("editor", b"show"), ("mixed", b"hide"), ("editor", b"quit")]:
                until(client, lambda: log.read_text().endswith(f"READY {state}\n"))
                frames.append(request())
                whites.append(patch_samples(frames[-1], state))
                client.stdin.write(step + b"\n")
                client.stdin.flush()
        assert log.read_text().splitlines() == ["READY editor", "READY mixed", "READY editor", "CLOSED"]
        assert max(high for _, high in whites) - min(low for low, _ in whites) <= 1, whites
        frames.append(request())
        patch_samples(frames[-1], "closed")
    archive = RUNTIME / "patches"
    archive.mkdir()
    for path in frames:
        path.rename(archive / path.name)
    print("patches: stable SDR editor before, during and after the PQ ramp")


assert os.getuid() != 0 and stat.S_IMODE(RUNTIME.stat().st_mode) == 0o700
exercise(False)
patches()
exercise(True)
