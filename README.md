# Yambaru

Yambaru is a Wayland compositor project for Linux. S00 provides native capability
probes, a Rust trackpad filter, deterministic replay and a NixOS input fixture.
The executable reports capabilities; it does not start a desktop session yet.
See [milestones](docs/TODO.md) and the [changelog](CHANGELOG.md).

## Build and check

Use x86_64 Linux with Nix and the `nix-command` and `flakes` experimental
features enabled. Run these commands from the checkout root. No global Rust or
libinput installation is needed.

```sh
nix develop -c cargo xtask verify S00
nix build
./result/bin/yambaru --probe
nix flake check -L
```

`verify S00` checks formatting, runs Clippy and locked workspace tests, probes
the host and compares two runs of `tests/traces/pad.trace`. The package build
checks the loaded libinput path without relying on the development environment.
Only Yambaru, the shell and tests use the temporary [three-finger drag change](https://github.com/George-Miao/nix-config/blob/main/unit/sys/niri/macbook-touchpad.patch#L1-L15).
Acceleration stays in Rust.

`nix flake check` also boots a NixOS guest. Use a Linux builder with KVM access
and the `kvm` and `nixos-test` system features. To run just the VM check:

```sh
nix build -L .#checks.x86_64-linux.yambaru-vm
```

The guest checks VKMS and creates a keyboard, mouse and Type B touchpad using
uinput. It checks how udev and libinput classify those devices. A host probe
that reports `pending` for a missing display or inaccessible input node is not
evidence of support or failure. Run the probe in the target session for native
results. The shell makes Mesa Lavapipe available alongside native Vulkan drivers;
set `VK_DRIVER_FILES` to select a specific ICD.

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
the resulting motions. For CI failures, download the `s00-failure` artifact and
pass the saved trace path to the same command at the recorded commit.
