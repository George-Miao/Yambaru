"""Run as the unprivileged tty owner. Only the VM driver can unplug VKMS."""

import json
import os
import signal
import stat
import sys
from contextlib import contextmanager
from pathlib import Path
from subprocess import PIPE, STDOUT, Popen, check_output
from time import monotonic, sleep

from PIL import Image


RUNTIME = Path(os.environ["XDG_RUNTIME_DIR"])
CONFIG = RUNTIME / "export.toml"
CLIENT, CONNECTOR = sys.argv[1:]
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
def launch(log, args):
    with log.open("w") as stream, Popen(args, stdin=PIPE, stdout=stream, stderr=STDOUT) as child:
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


def check_image(path, scene):
    with Image.open(path) as image:
        assert image.format == "PNG" and image.mode == "RGBA", image
        assert image.size == (1280, 720) and image.info["srgb"] in range(4)
        assert image.getextrema()[3] == (255, 255)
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


def exercise(armed):
    args = ["yambaru", "--native", "--drm-driver", "vkms", "--config", CONFIG]
    if armed:
        args.extend(["--export-sdr", CONNECTOR])
    log = RUNTIME / "daemon.log"
    client_log = RUNTIME / "client.log"
    files = {}
    replies = []

    def outcomes():
        return [line.rstrip() for line in log.read_text().splitlines(keepends=True)
                if line.startswith((SAVED, FAILED)) and line.endswith("\n")]

    def unchanged():
        actual = {p: file_state(p) for p in RUNTIME.glob("*.png")}
        assert actual == files, (list(actual), list(files))
        assert outcomes() == replies, outcomes()

    def request(scene=None):
        unchanged()
        daemon.send_signal(signal.SIGUSR1)
        until(daemon, lambda: len(outcomes()) > len(replies))
        result = outcomes()[len(replies)]
        replies.append(result)
        if scene is None:
            assert result.startswith(FAILED), result
            print(result)
        else:
            assert result.startswith(SAVED), result
            path = Path(result.removeprefix(SAVED))
            assert path.parent == RUNTIME and path.match("yambaru-sdr-*.png"), path
            assert path not in files, path
            files[path] = file_state(path)
            check_image(path, scene)
        unchanged()

    def reload(name, level, expected):
        configure(name, level)
        before = log.stat().st_size
        daemon.send_signal(signal.SIGHUP)
        until(daemon, lambda: expected in log.read_bytes()[before:])
        print(expected.decode())

    configure("initial", "1.0")
    with launch(log, args) as daemon:
        until(daemon, lambda: "WAYLAND_DISPLAY=yambaru-0 driver=" in log.read_text())
        until(daemon, lambda: (head := attached()) and head["presented_frame"] is not None)
        cmd = [CLIENT, "--ignored", "--exact", "scene", "--nocapture", "--test-threads=1"]
        with launch(client_log, cmd) as client:
            until(client, lambda: "scene 1 presented" in client_log.read_text())
            unchanged()
            if armed:
                reload("invalid", "undefined", b"yambaru: config reload rejected:")
                request(1)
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
                    request()
                finally:
                    RUNTIME.chmod(0o700)
                request(2)
                (RUNTIME / "detach").touch(exist_ok=False)
                until(daemon, lambda: not attached())
                request()
            client.stdin.write(b"quit\n")
            client.stdin.flush()
        assert "1 passed; 0 failed; 0 ignored" in client_log.read_text()
        daemon.terminate()
    unchanged()
    output = log.read_text()
    assert 'Inserted device layer "VK_LAYER_KHRONOS_validation"' in output
    for diagnostic in ("VUID-", "Validation Error", "SYNC-HAZARD", "ERROR: [Loader"):
        assert diagnostic not in output, diagnostic
    print(f"armed={armed}: {len(files)} owner-only exports, {len(replies)} responses")


assert os.getuid() != 0 and stat.S_IMODE(RUNTIME.stat().st_mode) == 0o700
exercise(False)
exercise(True)
