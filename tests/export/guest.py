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


def reload_config(daemon, *, accepted):
    log = RUNTIME / "daemon.log"
    expected = b"yambaru: config reload " + (b"accepted" if accepted else b"rejected:")
    before = log.stat().st_size
    daemon.send_signal(signal.SIGHUP)
    until(daemon, lambda: expected in log.read_bytes()[before:])
    print(expected.decode())


def exercise(armed):
    client_log = RUNTIME / "client.log"

    configure("initial", "1.0")
    with exports(armed) as (daemon, request, unchanged):
        cmd = [CLIENT, "--ignored", "--exact", "scene", "--nocapture", "--test-threads=1"]
        with launch(client_log, cmd) as client:
            until(client, lambda: "scene 1 presented" in client_log.read_text())
            unchanged()
            if armed:
                configure("invalid", "undefined")
                reload_config(daemon, accepted=False)
                check_image(request(), 1)
            else:
                daemon.send_signal(signal.SIGUSR1)
            client.stdin.write(b"next\n")
            client.stdin.flush()
            until(client, lambda: "scene 2 presented" in client_log.read_text())
            unchanged()
            if armed:
                configure("replacement", "0.21404114")
                reload_config(daemon, accepted=True)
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


def window_config(body, rate, open_ms=160, *, fps=5):
    shader = RUNTIME / "window.wgsl"
    shader.write_text(f"""
        fn window(pixel: vec4f, uv: vec2f, event: u32, progress: f32, seconds: f32,
                  extent: vec2f, scale: f32, white: f32) -> vec3f {{
            {body}
        }}
    """)
    CONFIG.write_text(f"""
        version = 1
        [outputs."{CONNECTOR}"]
        mode = "hdr"
        white_nits = 203
        [keyboard]
        repeat_rate_hz = {rate}
        [scene]
        private_apps = ["secret"]
        [scene.window]
        hook = "{shader}"
        opacity = 255
        inactive_dim = 0
        preview_dim = 0
        backdrop_dim = 0
        [scene.window.motion]
        reduced = true
        open_ms = {open_ms}
        [scene.window.background_fps]
        "visible" = {fps}
    """)


def window_sample(path, value, gain):
    # Neutral sRGB input, linear-light gain below the knee and 10% capture
    # headroom. All fixture values use the power branch of both transfers.
    linear = ((value / 255 + 0.055) / 1.055) ** 2.4
    expected = round(255 * (1.055 * (linear * gain / 1.1) ** (1 / 2.4) - 0.055))
    with capture(path) as image:
        # One scrolling column, centered in the left half of the 1280x720 head.
        rgb = image.crop((288, 328, 352, 392)).getextrema()[:3]
        for lo, hi in rgb:
            assert expected - 1 <= lo <= hi <= expected + 1, (value, gain, expected, rgb)
        print(f"window scene: source={value} gain={gain} expected={expected} rgb={rgb}")


def window_scene():
    # Stable event 0 has progress 1 and elapsed time 0. The hook must run
    # on a real client redraw without a timed screenshot or a synthetic tick.
    initial = "return pixel.rgb * 0.25 * select(0.0, progress - seconds, event == 0u);"
    replacement = "return pixel.rgb * 0.75 * select(0.0, progress - seconds, event == 0u);"
    log = RUNTIME / "window-client.log"
    frames = []

    def sample(value, gain, rate, *, fps=None):
        command = str(value) if fps is None else f"{value} {fps}"
        client.stdin.write(f"{command}\n".encode())
        client.stdin.flush()
        marker = f"window {len(frames) + 1} presented {value}\n"
        until(client, lambda: marker in log.read_text())
        if fps is not None:
            proof, = (line for line in log.read_text().splitlines()
                      if line.startswith(f"background fps={fps} hidden_ms="))
            assert proof.endswith(" restored"), proof
            print(proof)
        state = json.loads(check_output(["yam", "snapshot"], timeout=3))["native"]
        head, = state["outputs"]
        assert head["workspace"] is not None, head
        assert state["keyboard"]["repeat_rate_hz"] == rate, state["keyboard"]
        frames.append(request())
        window_sample(frames[-1], value, gain)

    window_config(initial, 31)
    with exports(True) as (daemon, request, _):
        cmd = [CLIENT, "--ignored", "--exact", "window_scene", "--nocapture", "--test-threads=1"]
        with launch(log, cmd) as client:
            sample(255, 0.25, 31)
            for value, body, duration in [
                (128, "return undefined;", 160),
                (192, "if event == 0u { return pixel.rgb; } " + replacement, 160),
                (224, replacement, 2001),
            ]:
                window_config(body, 47, duration)
                reload_config(daemon, accepted=False)
                sample(value, 0.25, 31)
            # Change only the invalid rate between proposals. Require the
            # running session to retain or replace all three settings together.
            window_config(replacement, 47, fps=31)
            reload_config(daemon, accepted=False)
            sample(128, 0.25, 31, fps=5)
            window_config(replacement, 47, fps=2)
            reload_config(daemon, accepted=True)
            sample(128, 0.75, 47, fps=2)
            client.stdin.write(b"quit\n")
            client.stdin.flush()
        assert "1 passed; 0 failed; 0 ignored" in log.read_text()
    archive = RUNTIME / "window-scene"
    archive.mkdir()
    for path in frames:
        path.rename(archive / path.name)
    print("window scene: accepted, retained and replaced pipeline verified")


def patch_samples(path, state, white_nits):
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
        # Independent ST 2084 EOTF for XR30 0/520/594/616/636/668/712/769.
        # For x = nits / white_nits, encode x / 1.1 as sRGB8, replacing x
        # above white with 1 + 0.1 * (x - 1) / (x - 0.9) before encoding.
        # The brightest steps can coincide after 8-bit quantization.
        anchors = {
            203: [0, 179, 244, 252, 253, 254, 255, 255],
            400: [0, 131, 181, 198, 215, 245, 253, 254],
        }
        targets = anchors[white_nits] if state == "mixed" else [0] * 8
        ramp = [neutral(136 + 16 * n, value) for n, value in enumerate(targets)]
        assert all(a[0] <= b[0] and a[1] <= b[1] for a, b in zip(ramp, ramp[1:])), ramp
        print(f"patches: {state} white_nits={white_nits} editor={white} ramp={ramp}")
        return white


def patch_config(white_nits):
    CONFIG.write_text(f"""
        version = 1
        [outputs."{CONNECTOR}"]
        mode = "hdr"
        white_nits = {white_nits}
    """)


def patch_frame(white_nits, previous=None):
    head = attached()
    assert head
    if previous is not None:
        for key in ("generation", "refresh_mhz"):
            assert head[key] == previous[key], (previous, head)
    policy = head["signal"]
    assert policy["requested"] == "hdr" and policy["sdr_white_nits"] == white_nits, head
    assert policy["target"] == "sdr" and policy["link_bpc"] is None and policy["peak_nits"] is None, head
    if not policy["settled"]:
        return False
    assert head["presented_frame"] is not None, head
    if previous is not None:
        assert head["presented_frame"] > previous["presented_frame"], (previous, head)
    assert policy["presented"] == "sdr" and policy["format"] == "XR24", head
    assert policy["fallback_reason"] == "edid" and policy["errno"] is None, head
    return head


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

    patch_config(203)
    frames = []
    whites = []
    with exports(True) as (daemon, request, _):
        # Read only stdout as the transition protocol. Keep presentation
        # receipts on stderr in the guest transcript.
        with launch(log, command, env, stderr=None) as client:
            for state, step in [("editor", b"show"), ("mixed", b"hide"), ("editor", b"quit")]:
                until(client, lambda: log.read_text().endswith(f"READY {state}\n"))
                frames.append(request())
                whites.append(patch_samples(frames[-1], state, 203))
                if state == "mixed":
                    previous = until(daemon, lambda: patch_frame(203))
                    for white_nits in (400, 203):
                        patch_config(white_nits)
                        reload_config(daemon, accepted=True)
                        verified = until(daemon, lambda: patch_frame(white_nits, previous))
                        frames.append(request())
                        whites.append(patch_samples(frames[-1], state, white_nits))
                        previous = patch_frame(white_nits, previous)
                        assert previous and previous["presented_frame"] == verified["presented_frame"]
                        assert client.poll() is None
                        assert log.read_text().endswith("READY mixed\n")
                client.stdin.write(step + b"\n")
                client.stdin.flush()
        assert log.read_text().splitlines() == ["READY editor", "READY mixed", "READY editor", "CLOSED"]
        assert max(high for _, high in whites) - min(low for low, _ in whites) <= 1, whites
        frames.append(request())
        patch_samples(frames[-1], "closed", 203)
    assert len(set(frames)) == 6, "editor, three mixed, editor and closed exports required"
    archive = RUNTIME / "patches"
    archive.mkdir()
    for path in frames:
        path.rename(archive / path.name)
    print("patches: stable SDR editor before, during and after the PQ ramp")
    print("patches: six private exports, live 203 -> 400 -> 203 on SDR/XR24 EDID fallback")


assert os.getuid() != 0 and stat.S_IMODE(RUNTIME.stat().st_mode) == 0o700
exercise(False)
patches()
window_scene()
exercise(True)
