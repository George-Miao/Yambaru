# Yambaru

Yambaru is a Wayland compositor for Linux. Run it headless, in a nested SDR
window on an existing Wayland desktop, or on an active seat with DRM and
libinput. Automated checks use VKMS. The optional native smoke test uses a
physical display.
See [milestones](docs/TODO.md) and the [changelog](CHANGELOG.md).

## Build and check

Use x86_64 Linux with Nix and the `nix-command` and `flakes` experimental
features enabled. Run these commands from the checkout root. No global Rust or
libinput installation is needed.

```sh
nix develop -c cargo xtask verify S04
nix build
./result/bin/yambaru --probe
nix flake check -L
```

`verify S04` runs S03, compares the Vulkan color path against a CPU reference,
exercises tagged Wayland surfaces and checks protected SDR exports. The VKMS
guests check HDR fallback through replug. They cannot prove physical HDR.

`verify S03` runs S02 and three release-renderer checks: offscreen composition,
Wayland clients with delayed DMA-BUF producers, and two virtual displays with
real DRM page flips. The checks use software Vulkan inside private guests.

`verify S02` runs S01, tests interactive moves between private Wayland clients
and boots the native input guest. It needs a Linux KVM builder. Without one,
run `nix develop -c cargo xtask verify S01` for the non-VM checks.

`verify S01` includes `verify S00` (formatting, Clippy, locked workspace tests,
a host probe and two identical runs of `tests/traces/pad.trace`). It also runs
two headless clients with seat input and IPC traffic, two foot terminals under
a private Weston Pixman host, and the supported WLCS cases. Run just those
fixtures with `nix develop -c cargo xtask headless` or build the sandboxed
`nix build -L .#checks.x86_64-linux.yambaru-headless` check.

The package checks its loaded libinput path without the development environment.
Only Yambaru, the shell and tests use the temporary [three-finger drag change](https://github.com/George-Miao/nix-config/blob/main/unit/sys/niri/macbook-touchpad.patch#L1-L15).
Acceleration stays in Rust.

`nix flake check` also boots NixOS guests. Use a Linux builder with KVM access
and the `kvm` and `nixos-test` system features. To run just the input and VKMS check:

```sh
nix build -L .#checks.x86_64-linux.yambaru-vm
```

The guest checks VKMS and creates a keyboard, mouse and Type B touchpad using
uinput. It compares stock and patched libinput, then runs Yambaru as an
unprivileged tty user. It checks page flips, text selection, file URI transfer
between two clients, cancellation on device removal and seat reactivation.
The guest needs no host input devices or GPU. A host probe
that reports `pending` for a missing display or inaccessible input node is not
evidence of support or failure. Run the probe in the target session for native
results. The shell makes Mesa Lavapipe available alongside native Vulkan drivers;
set `VK_DRIVER_FILES` to select a specific ICD.

To test the native smoke runner without switching the host VT, run:

```sh
nix build -L .#checks.x86_64-linux.yambaru-native-smoke
```

This guest arms the runner once in a second PAM login for the same user.
It runs two trials with a virtual touchpad and VKMS, checks that logind
returns to the original Wayland session after each trial, then stops the
runner. Virtual scanout does not prove physical display or touchpad behavior.

## Run a session

Use a private `XDG_RUNTIME_DIR` owned by your user with mode `0700`. To run
inside an existing Wayland session, leave the parent `WAYLAND_DISPLAY` set
for Yambaru and set the child display only for clients:

```sh
./result/bin/yambaru --nested --socket yambaru-0
```

From another terminal in the same environment:

```sh
nix develop -c env WAYLAND_DISPLAY=yambaru-0 foot &
./result/bin/yam version
./result/bin/yam snapshot
./result/bin/yam test-action
./result/bin/yam subscribe
```

Use `--headless` instead of `--nested` for virtual outputs with no parent.
Both accept `--socket NAME` (default `yambaru-0`, letters, digits, `_` or `-`)
and `--driver auto|io-uring|polling`. The startup line reports the selected
driver. Auto can fall back to polling; a forced driver fails if unavailable.
Stop with Ctrl-C or SIGTERM. No synthetic input command is exposed.

`yam` prints JSON. Subscribe starts with a snapshot, followed by ordered changes
or a fresh snapshot if the reader falls behind. Press F12 in the nested session
or run `yam test-action` to increment the same counter. Use
`yam test-action --expected-revision N` to reject a stale action without
changing the revision.

IPC uses `$XDG_RUNTIME_DIR/yambaru.sock`. To run a second instance, choose a
different Wayland name and export `YAMBARU_SOCKET` as a separate absolute path
in a private directory for both Yambaru and its `yam` clients. Existing endpoints
are not replaced.

## Native input and display

This is a test session, not an installable desktop. Only `--native` takes
control of a seat. Use a spare active tty as an unprivileged user with
libseat access (the guest uses logind), a connected DRM display and a private
`XDG_RUNTIME_DIR`. Do not take over a seat running an existing desktop.
Native output defaults to SDR. Yambaru selects a Vulkan device matching the DRM
display when available. The regular VKMS input guest uses software composition
without requiring a matching Vulkan device.

Before starting, open a second terminal as the same user, for example over
SSH. Use the same checkout and `XDG_RUNTIME_DIR` in both terminals. Switching
away from the active tty suspends the seat. Run `nix build`, then save this
example as `$XDG_RUNTIME_DIR/pads.toml`:

```toml
version = 1

[touchpad]
tap = true
drag = true
speed = 0.1

[pads."Yambaru Touchpad"]
speed = 0.3
resolution_x = 42
```

From the active tty, start the compositor in the foreground:

```sh
sh -c 'echo $$ > "$XDG_RUNTIME_DIR/yambaru.pid"; exec ./result/bin/yambaru --native --socket yambaru-0 --config "$XDG_RUNTIME_DIR/pads.toml"'
```

Omit `--config` to use the default profile. The VKMS guest adds
`--drm-driver vkms` instead of automatic DRM selection. The `--driver`
options select the async runtime, not a DRM driver.

From the second terminal, check the live state and launch a Wayland client.
The display can stay blank until a client connects.

```sh
pid=$(cat "$XDG_RUNTIME_DIR/yambaru.pid")
./result/bin/yam snapshot
nix develop -c env WAYLAND_DISPLAY=yambaru-0 foot &
```

When finished, send `kill -TERM "$pid"` from that terminal and wait for the
first terminal to return to its prompt.

### Output color and protected windows

Optional additions to the same version 1 file:

```toml
[outputs."DP-1"]
mode = "auto"
white_nits = 203

[outputs."HDMI-A-1"]
mode = "sdr"

[scene]
private_apps = ["org.example.Vault"]
# effect = "/absolute/path/to/panel.wgsl"
```

Use the exact connector names from `yam snapshot`. `sdr` is the safe default.
`auto` and an explicit `hdr` request both require a capable display, Vulkan
renderer, 10-bit framebuffer and a successful KMS transition. Neither forces
PQ onto an unsupported display. `white_nits` sets SDR reference white
(default 203, whole nits from 1 to 9090). Keep white below the display peak
with room for highlights. Unknown or insufficient capabilities keep that
head in SDR, independently of its neighbors.

Read `native.outputs[].signal` in an explicit snapshot. `requested` is policy,
`target` is the next render encoding, and `presented` and `format` describe
a confirmed flip, not a pending submission. Check `fallback_reason` and
`errno` after a rejected request. An `XR30` framebuffer and a `max bpc`
setting do not measure the link. `link_bpc` stays null without independent
evidence. If SDR restoration fails, do not treat the head as usable.

`private_apps` matches exact Wayland app IDs, not window titles. Protected
windows and their transients are excluded from the export and its effect
inputs. IDs are client supplied, not authenticated identities. Output rules
and protected IDs are startup settings. Retain them when reloading touchpad
or effect settings; restart the session to change them.

To try an animated panel over the middle of each output, set `scene.effect`
to the absolute path of [panel.wgsl](crates/yambaru-render/src/effects/panel.wgsl)
or your own regular UTF-8 WGSL file (up to 16 KiB). The hook takes a blurred
backdrop, time in seconds, progress and reference white. It returns a
premultiplied linear BT.2020 pixel, in units of 100 nits. It cannot choose
other samples. Send `kill -HUP "$pid"` after replacing the effect or config.
Remove `effect` and reload to turn the panel off. A rejected reload retains
the previous effect and touchpad settings together.

### One-shot SDR export

On a Vulkan session, append `--export-sdr DP-1` to the **native** launch
command to arm that connector. Arming does not create a file. From the
second terminal, with the PID of that session:

```sh
kill -USR1 "$pid"
```

Each accepted request exports one independently rendered sRGB PNG to a new
`$XDG_RUNTIME_DIR/yambaru-sdr-*.png` file (mode `0600`). Read the path or
failure in the compositor log. Wait for that result before sending another
signal. No capture is available over IPC. Without the option, SIGUSR1 does
nothing. Neither the unarmed nor the software-only Pixman session writes an
image. The runtime directory must support unnamed temporary files. Missing
or replaced heads, write failures and unsupported sizes (over 8192 x 4320
pixels in total) cannot publish a partial image. Use only non-sensitive test
content and remove the image when finished.

### Touchpad settings

`drag` requests native three-finger drag independently of tapping. Neither
setting changes tap-drag or drag lock. Speed ranges from -1 to 1. The optional
`resolution_x` is positive counts per millimeter and applies to both axes.
Without an override the device supplies the resolution. A device matches
its exact udev `ID_PATH` first, then its exact name. Missing fields inherit
`[touchpad]`. `yam snapshot` reports connected heads in `native.outputs`,
requested and effective pad settings, calibration source, fallback reason and
seat counters. Match heads by generation, not array index. A reconnected head
gets a new generation, and its `presented_frame` stays null until a completed
flip. There are no active heads while the seat is suspended.

Replace the file atomically and send `kill -HUP "$pid"` from the second terminal.
A rejected update leaves the previous profile in place. The file must be a
regular file of at most 64 KiB. An active grab keeps its previous settings
until release or cancellation. Check the compositor log for acceptance or
rejection, then use another snapshot to check effective settings.

If a device disconnects before the compositor receives the release, the drag
is canceled without dropping. This includes releases queued with a disconnect.
A drop already received while the device was connected stays committed.

### Optional native smoke test (Linux)

Unlike the [NixOS guest check](#build-and-check), a trial on your host
switches the active virtual terminal (VT). It requires Linux 5.3 or newer
for pidfds. Save your work, leave one display connected and note your
desktop's VT for recovery. Use a private machine with one local Wayland
or X11 desktop for your user on `seat0`.
Logind must allow the inactive local login to switch VTs. On minimal NixOS
systems, enable polkit (`security.polkit.enable = true;`) for this check.
The runner discovers that desktop, the spare login's VT, DRM driver and
display. While armed, other processes under your account can request a switch
through `$XDG_RUNTIME_DIR/yambaru-native-smoke.sock`. A locked, missing or
changed desktop blocks a trial. The runner never unlocks it or changes idle
policy. There is no idle timeout. Rebuilding does not update the running
Nix controller: use `stop`, then manually `arm` the new build.

**Without sudo**, log in on a spare VT as the same user. From the checkout
root choose one of these commands. `exec` replaces the spare login shell.
The runner returns you to your desktop. Add `--require-pad` after `arm` on
the Framework or whenever a missing touchpad should fail the test.

The guest uses `arm --require-pad --vkms` to select a single virtual output
instead of physical scanout. Both flags are accepted only by `arm`, not by
`run` or `stop`. `--vkms` alone does not isolate VT switches from the host.

```sh
# From source: Python 3.11+, yambaru, yam, foot, coreutils and systemd's
# loginctl on PATH, with systemd-logind and a working XDG_RUNTIME_DIR.
exec python3 -I -B tests/host/runner.py arm
```

```sh
# Alternatively, with Nix on x86_64 Linux:
nix build .#native-smoke && exec ./result/bin/yambaru-native-smoke arm
```

**From the desktop instead**, you can authorize one transient login with
the immutable Nix build. Use only the trusted, system-owned `systemd-run`
at its absolute path. Replace `tty8` with an unused VT. This starts the test
as your user, not root. The timeout only bounds login startup. This example
requires a touchpad; omit `--require-pad` for machines without one.

```sh
if [ -x /usr/bin/systemd-run ]; then
  launcher=/usr/bin/systemd-run
else
  launcher=/run/current-system/sw/bin/systemd-run
fi
[ -x "$launcher" ] && uid=$(id -u) && [ "$uid" -ne 0 ] &&
  out=$(nix build --print-out-paths .#native-smoke) &&
  sudo -k -- "$launcher" \
    --unit=yambaru-native-smoke --collect --service-type=exec --uid="$uid" \
    -p PAMName=login --setenv=XDG_SESSION_TYPE=tty -p NoNewPrivileges=yes \
    -p TTYPath=/dev/tty8 -p TTYReset=yes -p StandardInput=tty \
    -p StandardOutput=journal -p StandardError=journal -p TimeoutStartSec=10s \
    "$out/bin/yambaru-native-smoke" arm --require-pad
```

Request one trial from your desktop as the same user, without sudo:

```sh
python3 -I -B tests/host/runner.py run
# Or for the Nix build: ./result/bin/yambaru-native-smoke run
```

Each trial has a 45-second limit, including cleanup and return to your desktop.
It checks SDR page flips, a focused foot client and, when a touchpad is
detected, effective tap settings across on/off/on `SIGHUP` reloads. A missing
pad is reported as skipped unless required. This does not test gestures.
Use `stop` instead of `run` to disarm. If needed, switch back with Ctrl+Alt
and the function key for the original VT (for example, Ctrl+Alt+F2 for tty2).
For the transient login see `journalctl -u yambaru-native-smoke`.

### Physical qualification (pending)

On a Framework internal pad, keep `drag = true` and repeat with `tap = true`
and `tap = false`. Check the effective profile with `yam snapshot` after
each reload.

- Check fine pointing and drag from rest. With tapping enabled, check that
  a fast three-finger start moves on the first frame.
- Select text, move a tab and a title bar, and move a window with Super-drag.
- Drag a test file between two applications, continue with two fingers and
  lift. Require one drop, continuous motion, balanced presses and releases,
  and no workspace switch.

Record kernel, driver, device model, display mode, scale and signal depth.
The VKMS guest cannot qualify physical touchpad feel.

## Conformance scope

`tests/wlcs/run.sh` lists the required cases. The development shell and
headless check use WLCS 1.8.1 with [fixture corrections](nix/patches/wlcs-s01-fixtures.patch)
for XDG commit ordering, sibling stacking and truncating a test buffer in
release builds. In the comparison run, upstream WLCS passed 76 of the 108
selected cases. The corrected runner passed all 108. This is not a full or
unmodified WLCS pass. Installing Yambaru does not replace system WLCS.

## Offscreen renderer

```sh
nix build -L .#checks.x86_64-linux.yambaru-offscreen
```

This runs release tests in a private NixOS guest with pinned Lavapipe, Vulkan
synchronization validation and the guest's `/dev/udmabuf`. Tests compare
offscreen pixels, import real DMA-BUF allocations and exercise release ordering
across GPU reads and scanout leases. The log includes submission and GPU timing
percentiles. These are software renderer measurements, not physical display
timings or proof of native page flips.

To run the same suites locally, use `nix develop -c cargo xtask offscreen`.
This requires read/write access to `/dev/udmabuf`. Use the guest if this device
is unavailable; no host GPU or change to device permissions is required.

## Presentation and synchronization

```sh
nix build -L .#checks.x86_64-linux.yambaru-wire
nix build -L .#checks.x86_64-linux.yambaru-multihead
```

The wire guest runs a private Weston client check and two Yambaru clients
with controlled flip completions. It stalls one display, checks that the other
display, input and timers still progress, and delays a DMA-BUF producer with a
real VGEM fence. A separate steady workload runs without deliberate stalls,
using synthetic pointer input, a 128x128 SHM surface per head and controlled
flip completions. The log reports sample counts, missed deadlines and per-output
p50/p99 times in microseconds for input delay, CPU preparation, recording,
submission and GPU execution. These measurements include software Vulkan and
validation overhead. They are not physical input-to-display latency, and the
check does not enforce a timing budget.

DMA-BUF clients can use implicit synchronization or supply an explicit
`sync_file` acquire fence through `zwp_linux_explicit_synchronization_v1`
version 1. The wire guest checks a fence from a separate allocation, so waiting
on the submitted buffer's implicit fence alone cannot satisfy the test.

The guest also exercises DRM timeline points on an independent virtual GPU.
This does not make it the renderer's device. The compositor withholds the
Wayland syncobj global unless the matching device supports timelines and
separately exported handles for the same timeline can be identified reliably.
The stock guest kernel does not provide that identity guarantee.

The multihead and export guests use the newer pinned kernel for configurable
VKMS. The multihead guest runs Lavapipe on two SDR heads, disconnects one,
and checks its replacement and the surviving head. The client compares
presentation times and sequences against DRM flip completions. The color samples
are from images submitted to KMS, not read back from a panel. This test does
not claim hardware timestamps, physical refresh timing or HDR support.

## Color qualification

```sh
nix build -L .#checks.x86_64-linux.yambaru-color
nix build -L .#checks.x86_64-linux.yambaru-export
```

These checks use pinned Lavapipe and Vulkan validation. Only the test build
can pair a virtual DRM display with an unrelated software Vulkan device.
The export guest runs the actual daemon, presents private and public windows,
checks exported pixels and exercises failed requests. It also drives the same
`yambaru-patches` client used below. This client runs from the checkout, not
from the installed daemon package.

### Physical HDR and mixed displays (pending)

Use an authorized, otherwise empty native session on the Radeon RX 6900 XT.
Start with one PQ display at scale 1 and at least 640 x 480. Use its actual
connector in the [output settings](#output-color-and-protected-windows).
Request `hdr` with 203 nits reference white. Leave `scene.effect` off and
`private_apps` empty for the first run. For example, save `session.toml`
with the following settings, replacing `DP-1` in both places as needed:

```toml
version = 1

[outputs."DP-1"]
mode = "hdr"
white_nits = 203
```

On the active tty, start a new foreground session. `exec` preserves the PID
in its private IPC socket name:

```sh
nix build
sh -c 'export YAMBARU_SOCKET="$XDG_RUNTIME_DIR/yambaru-hdr-$$.sock"
  echo "$YAMBARU_SOCKET"
  exec ./result/bin/yambaru --native \
  --socket yambaru-0 --drm-driver amdgpu --config "$PWD/session.toml" \
  --export-sdr DP-1'
```

Wait for `WAYLAND_DISPLAY=yambaru-0` from this process. In a separate
control terminal with the same `XDG_RUNTIME_DIR`, paste the full socket
path printed by this launch:

```sh
printf 'HDR session socket: '
read -r YAMBARU_SOCKET
export YAMBARU_SOCKET
./result/bin/yam snapshot
```

Continue only while that foreground process is running and the snapshot
shows the intended active seat and connector. Repeat the socket handoff after
every restart.

The driver filter is not a device selector. Record the card, monitor model,
EDID, connector, mode, refresh and analyzer settings. From another terminal
on the same host as the same user, without switching VTs, run:

```sh
nix develop -c cargo run --locked -p yambaru-render-tests --bin yambaru-patches -- \
  --socket "$XDG_RUNTIME_DIR/yambaru-0"
```

Keep other clients closed. The session places one untagged editor on each
output, then one tagged PQ window beside each editor. Move the cursor away
from the top row of patches. Coordinates below are output-local pixels from
the top left, at scale 1.

1. Wait for `READY editor`. Sample the white editor at `(64, 48)`.
2. Type `show` and press Enter. At `READY mixed`, measure the same editor
   and read the eight neutral patches at `y = 48`, from `x = 136` through
   `248` in steps of 16. Their input codes are 0, 520, 594, 616, 636, 668,
   712 and 769 (about 0, 100, 203, 250, 300, 400, 600 and 1000 nits).
   Check distinct highlights below the reported peak. In the control terminal
   request a [one-shot SDR export](#one-shot-sdr-export). This checks both
   socket peers and signals only the original process via a Linux pidfd:

   ```sh
   nix shell --inputs-from . nixpkgs#python3 -c python3 -I - <<'PY'
   import os, re, signal, socket, struct
   from pathlib import Path

   root = Path(os.environ["XDG_RUNTIME_DIR"])
   ipc = Path(os.environ["YAMBARU_SOCKET"])
   match = re.fullmatch(r"yambaru-hdr-([1-9][0-9]*)\.sock", ipc.name)
   if not match or not root.is_absolute() or ipc.parent != root:
       raise SystemExit("Expected this launch's HDR session socket")
   pid = int(match[1])
   fd = os.pidfd_open(pid)
   for path in (ipc, root / "yambaru-0"):
       with socket.socket(socket.AF_UNIX) as peer:
           peer.connect(str(path))
           cred = peer.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
           if struct.unpack("iII", cred)[:2] != (pid, os.geteuid()):
               raise SystemExit("Wrong session; no signal sent")
   signal.pidfd_send_signal(fd, signal.SIGUSR1)
   PY
   ```

   Compare the independent SDR rendering. A PNG is not a link measurement.
3. Type `hide`. At `READY editor`, remeasure the white patch. With the same
   output transform throughout, require stability within one output code
   across the three readings. Type `quit` and wait for `CLOSED`.

Bracket each reading with `./result/bin/yam snapshot` from a separate shell.
Save the snapshots and analyzer trace together. Check the same connector,
generation, confirmed encoding and timing before and after. Record the
presented frame IDs, white, peak and format. Client readiness alone does
not establish HDR. Require confirmed PQ and XR30 on the HDR head and
independently verify **active** RGB at 10 or more bits per component,
BT.2020 RGB, ST 2084 EOTF and static metadata type 1 with an inline DP or
HDMI analyzer at that timing.

Repeat with a second display configured for `sdr`, checking both displays
and the SDR export. Try `panel.wgsl` separately to check the animated panel
without changing the baseline. Restart the client after a topology change
or VT switch. Repeat after replug and seat resume. With an SDR-only sink on
the HDR-requesting connector, check the specific fallback, confirmed SDR,
default colorimetry, no HDR metadata and continued operation of the other
head. A parked head or lost signal is not a successful fallback. No physical
link or panel measurement is implied by the software checks.

## Native probes

By default, `--probe` leaves KMS pending and never opens a primary DRM node.
Opening one could implicitly acquire DRM master. Use `--probe --kms-stdin` with
an already open, dedicated KMS descriptor on standard input. In the isolated
test guest only, use Bash to select the pinned kernel's VKMS device before
opening it. QEMU's display can own the first card.

```bash
(
  cards=(/sys/bus/faux/devices/vkms/drm/card[0-9]*)
  if (( ${#cards[@]} != 1 )) || [[ ! ${cards[0]##*/} =~ ^card[0-9]+$ ]]; then
    echo "Expected exactly one VKMS card" >&2
    exit 1
  fi
  grep -qx connected "${cards[0]}"/card*-*/status </dev/null || exit 1
  yambaru --probe --kms-stdin < "/dev/dri/${cards[0]##*/}"
)
```

## Reproduce a trace

```sh
nix develop -c cargo xtask replay tests/traces/pad.trace
```

The first record sets the seed. Each following record starts with an absolute
microsecond timestamp. `motion` takes raw unaccelerated X and Y counts; `sample`
draws a pair from the seeded generator. `pad` and `recalibrate` use the X-axis
resolution in counts per millimeter. Replay compares state and effects and prints
the resulting motions. For CI failures, download the `s04-failure` artifact and
pass the saved trace path to the same command at the recorded commit. For raw
device failures, use the VM check instead. Its log in `target/ci/verify.log`
includes the client events and session snapshots with revisions and frames.
The artifact also includes the guest device definitions and lockfile hashes.
