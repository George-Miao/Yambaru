# Yambaru

Yambaru is a Wayland compositor for Linux. Run it headless, in a nested SDR
window on an existing Wayland desktop, or on an active seat with DRM and
libinput. Native testing uses VKMS, not a physical display.
See [milestones](docs/TODO.md) and the [changelog](CHANGELOG.md).

## Build and check

Use x86_64 Linux with Nix and the `nix-command` and `flakes` experimental
features enabled. Run these commands from the checkout root. No global Rust or
libinput installation is needed.

```sh
nix develop -c cargo xtask verify S03
nix build
./result/bin/yambaru --probe
nix flake check -L
```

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
Native output is SDR. The compositor selects a Vulkan device matching the DRM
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

Only the multihead guest uses the newer kernel in the Nix pin for configurable
VKMS. It runs a test-only Lavapipe session on two SDR heads, disconnects one,
and checks its replacement and the surviving head. The client compares
presentation times and sequences against DRM flip completions. The color samples
are from images submitted to KMS, not read back from a panel. This test does
not claim hardware timestamps, physical refresh timing or HDR support.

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
the resulting motions. For CI failures, download the `s03-failure` artifact and
pass the saved trace path to the same command at the recorded commit. For raw
device failures, use the VM check instead. Its log in `target/ci/verify.log`
includes the client events and session snapshots with revisions and frames.
The artifact also includes the guest device definitions and lockfile hashes.
