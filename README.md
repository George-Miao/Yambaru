# Yambaru

Yambaru is a Wayland compositor for Linux. Run a headless session or a nested
SDR window on an existing Wayland desktop. Native display control is not yet
available.
See [milestones](docs/TODO.md) and the [changelog](CHANGELOG.md).

## Build and check

Use x86_64 Linux with Nix and the `nix-command` and `flakes` experimental
features enabled. Run these commands from the checkout root. No global Rust or
libinput installation is needed.

```sh
nix develop -c cargo xtask verify S01
nix build
./result/bin/yambaru --probe
nix flake check -L
```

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
uinput. It checks how udev and libinput classify those devices. A host probe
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
WAYLAND_DISPLAY=yambaru-0 foot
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
the resulting motions. For CI failures, download the `s01-failure` artifact and
pass the saved trace path to the same command at the recorded commit.
