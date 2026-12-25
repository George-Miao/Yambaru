# Changelog

Changes are grouped by [delivery stage](docs/TODO.md) and use the same item IDs as the checklist. Open items and pending exit checks stay in the checklist.

## [S10](docs/TODO.md#s10) - Performance and gaming

### Unreleased

- **S10.1** Added a single-thread baseline to `cargo xtask verify S03`. It reports input, CPU preparation, Vulkan recording and submission, GPU time and missed deadlines per output, separately from the stalled-output test.

## [S04](docs/TODO.md#s04) - HDR, effects and SDR capture

### Unreleased

- **S04.1** Vulkan sessions now display untagged sRGB and tagged PQ clients together. Color and alpha follow each buffer, with 203-nit SDR white by default. `yambaru-patches` presents a fixed editor reference and a switchable HDR ramp on an explicitly selected Wayland socket.
- **S04.2** Added local WGSL panels and one-shot SDR export. Start a native Vulkan session with `--export-sdr CONNECTOR`, then send SIGUSR1 for a private PNG. Protected windows and their transients stay out of the export, including its blurred backdrop. A failed effect reload keeps the previous panel.
- **S04.3** Added per-connector `sdr`, `auto` and `hdr` policies with SDR as the default. `yam snapshot` distinguishes the requested setting, render target and confirmed signal, and reports fallback reasons. A failed SDR restore stops that output and cancels pending exports. The Framework run confirmed SDR/XR24 only. The RX 6900 XT was skipped and link depth remains unmeasured.

## [S03](docs/TODO.md#s03) - Rendering and buffer lifetime

### 2026-12-25

- **S03.1** Added Vulkan composition for Wayland SHM and linear DMA-BUF clients with a software cursor and linear RGBA16F working images. Native sessions match the renderer to the DRM card and retain the SDR software path when no matching renderer is available at startup.
- **S03.2** Added implicit and explicit fence waits and per-commit releases. Shared buffers stay in use through their last read and scanout. The compositor withholds the DRM timeline protocol on kernels that cannot distinguish exports reliably.
- **S03.3** Outputs now present independently. `yam snapshot` reports `native.outputs` instead of `native.output`, with an empty list when no output is active. Presentation feedback follows confirmed flips, not frame callbacks. Fully covered commits wait for visibility or are discarded on supersession. Without an exportable fence, the compositor now checks for completion within the current refresh.

## [S02](docs/TODO.md#s02) - Native display and trackpad

### Unreleased

- **S02.1** Added `yambaru --native` for SDR output through libseat and DRM. `yam snapshot` reports the active connector, mode and last completed flip. Verified 2880x1920 at 120 Hz on the Framework Laptop 13 Pro with Intel `xe`. The optional Linux [native smoke test](README.md#optional-native-smoke-test-linux) discovers the display and driver and returns to the desktop after each trial. Arm it from a console login or authorize one temporary service. Repeated runs and stopping need no sudo. A concurrent trial still gets `busy`, but the next trial can start as soon as the last result arrives. The NixOS guest check covers display-only machines, repeated trials and caller disconnects without switching the host desktop.
- **S02.2** Added native three-finger drag, pointer selection, serial-checked window moves and file URI transfers between clients. Set tap and drag independently in `--config PATH`. Send SIGHUP to reload. Changes wait for the current grab to finish. On the Framework, native drag stayed enabled as tapping switched off and back on. `arm --require-pad` now accepts a pad that appears after the first flip but before the startup deadline. If no pad appears, the trial fails with that flag and reports a skipped touchpad check without it.
- **S02.3** Added a VM comparison against stock libinput for fast starts, lift and recontact. On an internal pad with tapping enabled, the patched library presses the left button and delivers any pending motion in the decision frame. Four-finger gestures remain separate.
- **S02.4** Pointing and three-finger dragging now use the same per-pad acceleration. `yam snapshot` reports the effective speed, X-axis resolution and calibration source. The Framework's internal pad supplied 24 units/mm. An explicit resolution overrides the device value; unavailable calibration falls back to libinput.

## [S01](docs/TODO.md#s01) - Wayland and IPC on Compio

### 2026-12-25

- **S01.1** Added headless and nested SDR sessions for XDG clients using shared memory. Clients can open popups, use subsurfaces and cursors, receive frame callbacks and get accelerated and raw relative motion while the pointer is locked. Fixed nested startup on niri when a legacy Wayland seat supplies a valid keyboard map without a trailing NUL.
- **S01.2** Added `yam version`, `yam snapshot`, `yam subscribe` and `yam test-action`. The compositor authenticates local peers on a private Unix socket and rejects frames over 1 MiB.
- **S01.3** Subscriptions start with a snapshot and stream ordered changes. `yam` resynchronizes after a gap without accepting older state from the same session. Accepted actions get one revision and one matching event.
- **S01.4** Added `--driver auto`, `--driver io-uring` and `--driver polling`. Direct Compio readiness keeps timers, input and parent-window events moving under load without a calloop adapter.

## [S00](docs/TODO.md#s00) - Build and contracts

### 2026-12-25

- **S00.1** Added a pinned Nix devshell and locked Rust workspace. `nix develop -c cargo fmt --all` uses nightly rustfmt for the Rust 2024 profile and groups imports as specified in [rustfmt.toml](rustfmt.toml). The compiler stays on stable. Shared dependency versions and paths now live in `[workspace.dependencies]`. The shell, package and tests use libinput 1.32.0 with only the three-finger drag patch. The system library is unchanged.
- **S00.2** Added `yambaru --probe` for input calibration and drag support, Wayland color protocols, Vulkan DMA-BUF import and fences. Use `--probe --kms-stdin` with an open DRM descriptor to inspect KMS properties without opening a display device automatically.
- **S00.3** Added `cargo xtask verify S00` and `cargo xtask replay <trace>`, seeded replay, headless XDG/SHM clients and simulated display and GPU events. CI checks the workspace and boots a NixOS guest with VKMS, a keyboard, a mouse and an internal touchpad.
- **S00.4** Added per-pad acceleration for timestamped raw motion. The filter preserves fractional deltas, defaults to speed `0.1` and resets its velocity estimate after idle or recalibration.
