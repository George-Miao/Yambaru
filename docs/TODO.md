# Yambaru implementation plan and checklist

Use the [delivery map](#delivery-map) to find a stage. Each checklist has expandable requirements, references and exit criteria followed by the evidence so far. Check an item after review, integration and passing checks. Leave the stage exit open for missing evidence, including required hardware runs. The [changelog](../CHANGELOG.md) uses the same item IDs.

See [AGENTS.md](../AGENTS.md) for ownership and review, and the README for the [target demo](../README.md#target-demo), [runtime contracts](../README.md#architecture) and [test fixtures](../README.md#test-pipeline).

**Active: directional response and frame pacing (S10.1).** The [Framework run](#s10) and the Pixman guest both showed about 70 ms extra delay on left focus. Isolate layout waits from client redraw, GPU readiness and display time. Measure workspace travel separately. Gate A needs physical pad and HDR evidence. Gate B needs the native demo. Gate C needs the [pointer confinement check](#s10) and performance qualification. Gate D still needs physical device combinations.

## Delivery map

The gates group S00-S04 (input and graphics), S05-S07 (first usable desktop), S08-S10 (daily use and compatibility) and S11 (independently qualified specialist features). S00 establishes the shared contracts. S01.1, S01.2 and S03.1 can then run in parallel. S08 and S09 can run in parallel after Gate B.

| Stage | Depends on | Exit target |
|---|---|---|
| [S00](#s00) | New or existing checkout | Default devshell, Rust trackpad acceleration, replay and VM boot |
| [S01](#s01) | S00 | Two headless clients, relative motion, nested session and Compio IPC |
| [S02](#s02) | S01 seat and test client | Native SDR, calibrated libinput motion and VM drag |
| [S03](#s03) | S00 contracts, S01 client for integration | Vulkan composition and safe buffer retirement |
| [S04](#s04) · A | S02 + S03 | Verified mixed HDR, SDR capture and effects |
| [S05](#s05) | Gate A | Dynamic workspaces, tags and two layouts |
| [S06](#s06) | S05 | Navigation, overview, input and animation |
| [S07](#s07) · B | S05 + S06 | Installable desktop with lock, rules and Waybar |
| [S08](#s08) | Gate B | Extended layouts, window tools and accessibility |
| [S09](#s09) | Gate B | XWayland, portal sharing and remote input policy |
| [S10](#s10) · C | S08 + S09 | Tested gaming and presentation optimizations |
| [S11](#s11) · D | Gate C | Individually qualified specialist features |

Use [Wayland-Feature-Plan.md](references/Wayland-Feature-Plan.md) for the 155 inventory rows, [Wayland-Compositor-RFC.md](references/Wayland-Compositor-RFC.md) for ownership and color math, and [Smithay-Feature-Survey.md](references/Smithay-Feature-Survey.md) for design precedents.

See the [inventory index](#feature-inventory-index) for row assignments and [deferred scope](#deferred-scope) for work outside the gates.

### Daily-driver priorities

Work in this order where prerequisites allow. These follow-ups do not change the original inventory counts or turn software checks into hardware qualification.

1. [Responsiveness](#s10) - remove unnecessary waits before the first change and improve sustained pacing.
2. [Scriptable desktop actions](#s07) - control the same actions as shortcuts from `yam`.
3. [Window rules](#s07) - match titles and app IDs and apply rules to existing windows.
4. [Live monitor configuration](#s07) - dock and reconfigure without logging out.
5. [Defaults and onboarding](#s07) - usable first login, editable shortcuts and an optional guided tour.
6. [Physical reliability](#s07) - qualify [touchpad gestures](#s02), lock, sleep, docking, recovery and [HDR](#s04).
7. [Visual polish](#s06) - consistent transitions, blur and safe desktop effects.

## S00

**Build and contracts** | Passed | Integration, Session, Test infrastructure

- [x] **S00.1** Pin the default devshell and both lockfiles. Use nightly rustfmt for the Rust 2024 style profile with a stable compiler. Inherit shared dependencies from the workspace and retain per-crate features. Scope the three-finger drag patch to Yambaru and verify the packaged binary loads it.
- [x] **S00.2** Provide build, runtime and guest dependencies. Probe input, color protocols, DMA-BUF import, fences and KMS properties, reporting required shims.
- [x] **S00.3** Wire the Rust workspace, CI and `cargo xtask` to seeded replay, a manual clock, XDG clients, simulated outputs, delayed GPU completion and a bootable VM.
- [x] **S00.4** Apply analytic gain once per pad to timestamped raw motion. Test fractional motion, both joins, the tail, calibration and history resets.
- [x] **Exit** The replay check reproduced seed 721 twice. Equivalent motion matched at two resolutions. `nix flake check -L` booted a KVM guest with VKMS and an internal 31 units/mm pad reporting native drag support.

<details>
<summary>S00 requirements: Create the build and contracts</summary>

**Implementors** Integration, Session and Test infrastructure. **Read** RFC §§1 and 4, [Anvil’s backend guide](https://github.com/Smithay/smithay/blob/master/anvil/README.md) and the [Compio workspace](https://github.com/compio-rs/compio).

**S00.1 - Default development shell.** Pin nixpkgs and `github:numtide/devshell` in `flake.nix`. Apply `devshell.overlays.default` and use `pkgs.devshell.mkShell` for [`devShells.<system>.default`](https://nix.dev/manual/nix/latest/command-ref/new-cli/nix3-develop.html). Commit `flake.lock` and `Cargo.lock`. Use the same dependency definitions for the shell, packages and CI.

**Three-finger drag override.** Integration copies only the [three-finger drag hunk](https://github.com/George-Miao/nix-config/blob/main/unit/sys/niri/macbook-touchpad.patch#L1-L15) for `src/evdev-mt-touchpad-gestures.c` into `nix/patches/libinput-3fg-drag.patch`. Append it to existing patches with `pkgs.libinput.overrideAttrs`. Scope the result to Yambaru’s package, default devshell and tests. Verify the packaged compositor loads that build. Keep acceleration in Rust under S00.4. Retire the drag patch when upstream passes the S02 fast-start regression.

**S00.2 - Dependencies and probes.** Supply Rust, Cargo, rustfmt, Clippy, the C toolchain, pkg-config, Wayland tools, libinput, XKB, udev, libseat, GBM, libdrm, Vulkan loader, validation layers, Mesa Lavapipe, XWayland, PipeWire, foot, libinput tools, WLCS, QEMU and guest test dependencies through the flake. Probe native drag, unaccelerated motion, axis resolution, color protocols, DMA-BUF import, fences and KMS properties. Emit capabilities and shim requirements as test output.

**S00.3 - Test harness.** Integration wires the workspace, CI, [feature checks](../README.md#build-and-check), `cargo xtask verify` and `cargo xtask replay <trace>`. Test infrastructure owns XDG clients, a manual clock, seeded event replay, fake connectors, delayed GPU completions and the [bootable VM](../README.md#vm-fixture-and-first-regression). Record the submitting thread ID.

**S00.4 - Trackpad acceleration.** Session owns a pure Rust filter per pad. Use [the analytic MacBook gain](https://github.com/George-Miao/nix-config/blob/main/unit/sys/niri/macbook-touchpad.patch#L25-L55) from the first motion test. Estimate physical speed from unaccelerated deltas and event timestamps in µs. Apply the [speed factor and DPI normalization](https://github.com/mix-mirror/libinput/blob/1.32.0/src/filter-touchpad.c#L93-L137) once, with speed setting `0.1` by default. Preserve fractional `f64` motion with zero dead zone. Use the finite rest gain on the first event, after idle and on non-increasing timestamps. Reset history on resume, recalibration or removal.

**Acceptance.** From a clean worktree, `nix develop -c cargo xtask rust` replays identical traces twice. Check gain near zero, at both joins and in the square-root tail against reference values. Repeat equivalent physical motion at two device resolutions. `nix flake check` boots the VM and confirms VKMS plus a recognized virtual touchpad.

</details>

Physical drag and fast-start tests belong to S02. The VM confirmed device recognition only.

**S00.1** Use the pinned development shell for omp's Rust language server, including standard library sources. Check navigation across crate boundaries from outside the shell.

**S00.3** The nine private session suites ran 187 Wayland harness cases under feature names. All 108 selected WLCS cases passed with the renamed fixture patch. The input trace replayed identically twice and the six retired numbered selectors returned usage errors. The native, headless, renderer and color Nix checks evaluated; this rename did not repeat the VM runs.

## S01

**Wayland and IPC on Compio** | Passed | Session, Services, Test infrastructure

- [x] **S01.1** Run headless and nested XDG/SHM sessions with seats, popups, subsurfaces, callbacks and relative motion, including pointer lock.
- [x] **S01.2** Add `yam version`, `snapshot`, `subscribe` and `test-action` over authenticated, bounded Unix socket IPC.
- [x] **S01.3** Order snapshots and deltas by revision, resync gaps and settle all admitted requests on failure or shutdown.
- [x] **S01.4** Require Compio 0.20.0-beta.2 on `io_uring` for sessions, `yam` and fixtures. Verified ring use, rejection on denied setup, timer progress under load, shutdown and descriptor cleanup.
- [x] **Exit** The headless checks mapped, resized and closed two headless clients and two nested `foot` clients. With 24 IPC clients, input and timers progressed and each accepted action yielded one matching event. Separate shutdown tests confirmed that all admitted requests settled.

<details>
<summary>S01 requirements: Run a Wayland client and IPC on Compio</summary>

**Implementors** Session, Services and Test infrastructure. **Needs** S00. **Read** [Wayland core](https://wayland.app/protocols/wayland), [XDG shell](https://wayland.app/protocols/xdg-shell), [UnixListener](https://docs.rs/compio/latest/compio/net/struct.UnixListener.html) and [Compio filesystem operations](https://docs.rs/compio/latest/compio/fs/index.html).

**S01.1 - Nested session.** Use [PollFd](https://docs.rs/compio-runtime/latest/compio_runtime/fd/struct.PollFd.html) for the [listener](https://docs.rs/wayland-server/latest/wayland_server/struct.ListeningSocket.html) and [display](https://docs.rs/wayland-server/latest/wayland_server/struct.Display.html). Accept, dispatch and flush on each relevant turn. Support XDG configure, SHM, seats, cursor, popups, subsurfaces and callbacks on nested SDR and headless targets. Feed synthetic pad events through S00.4. Use nested host cursor positions directly. For [relative pointers](https://wayland.app/protocols/relative-pointer-unstable-v1), send the computed delta alongside the original unaccelerated vector and timestamp, including during pointer lock.

**S01.2 - IPC.** Implement `yam version`, `yam snapshot`, `yam subscribe` and a test action. Use a private Unix socket, peer credentials, versioned length-prefixed JSON, a 1 MiB frame cap and bounded subscriber queues.

**S01.3 - Ordering.** Send a snapshot at revision R and subsequent deltas in order. Resync on gaps. Use one reducer for IPC and bindings. Exercise failed tasks, one-slot queues and shutdown.

**S01.4 - Completion driver.** Use only io_uring. Test quiet timers, queued input, nested idles, earlier deadlines, removal, heavy IPC and shutdown. Confirm timely wakes, idle sleep and descriptor cleanup. If the kernel or sandbox denies ring creation, fail startup rather than switching backends.

**Acceptance.** Two headless clients map, resize and close. Repeat with `foot` nested. Each accepted `yam` action yields one revision and one matching subscription event. Seat input and timers progress under load. Every admitted request settles on shutdown.

</details>

The 108 selected WLCS cases passed with test-only fixes to the pinned 1.8.1 fixtures for XDG commits, stacking assertions and release-build file sizing. This is not a pass against unmodified upstream WLCS.

On the Framework Laptop 13 Pro, the packaged nested session on niri 26.04 displayed `foot`. `yam test-action` advanced the revision from 0 to 1 and `yam snapshot` confirmed it. The nested regression covers legacy keymaps without a trailing NUL and malformed maps.

## S02

**Native display and trackpad** | VM, Framework scanout and Framework desktop trials passed. Physical gestures pending. | Display, Session, Test infrastructure

- [x] **S02.1** Acquire the seat and present SDR on VKMS and DRM. Handle suspend, unplug, zero outputs, resume and replug.
- [x] **S02.2** Enable native three-finger drag per pad and route grabs, moves and serial-validated URI transfers through normal pointer input.
- [x] **S02.3** Deliver the first fast drag frame, preserve tap and recontact semantics, reserve four fingers and balance buttons on interruption.
- [x] **S02.4** Calibrate both axes from X resolution, filter pointing and dragging before clipping, and report calibration fallback.
- [ ] **Exit** On a physical internal pad with tapping enabled, verify that a fast three-finger drag delivers its first motion in the press frame. With tapping both on and off, check fine pointing and dragging from rest, selection, tab and title-bar moves, Mod-drag and cross-app file drops. Require continuous motion, balanced buttons and no unintended workspace switches.

<details>
<summary>S02 requirements: Native display and trackpad</summary>

**Implementors** Display, Session and Test infrastructure. **Needs** S01 seat and client. **Read** RFC §3, [libinput three-finger drag](https://wayland.freedesktop.org/libinput/doc/latest/drag-3fg.html), [Rust device configuration](https://docs.rs/input/latest/input/struct.Device.html) and [fast swipe behavior](https://www.mail-archive.com/wayland-devel@lists.freedesktop.org/msg44047.html).

**S02.1 - Native session.** Acquire a seat, enumerate devices and select a primary plane and known SDR mode. Start with CPU copies into DRM dumb buffers for VKMS and native SDR. Match connectors and EDIDs. Test suspend, unplug, zero outputs, resume and replug. Verify source ownership for libseat, udev, libinput and DRM.

**S02.2 - Native three-finger drag.** Enable it per capable pad on add, resume and reload. Feed libinput’s button and motion events into normal pointer grabs, XDG moves and data-device drags. Validate the initiating serial and transfer a test URI between clients. Keep tap, tap-drag and drag lock independent. Defer changes during grabs.

**S02.3 - Gestures.** With tap-to-click and three-finger drag enabled on an internal pad, start dragging at the first drag-or-swipe decision. Libinput emits the left press and pending motion in that frame, even for fast starts. Preserve upstream behavior for other configurations, lift and recontact. Reserve four fingers for navigation. Consume residual three-finger swipes and balance button state on cancellation, lock or unplug.

**S02.4 - Native motion.** Feed [Smithay’s libinput deltas](https://smithay.github.io/smithay/src/smithay/backend/libinput/mod.rs.html#264-290) from `delta_unaccel()` into S00.4 before clipping or coalescing. Both axes use the [pad’s X resolution](https://github.com/mix-mirror/libinput/blob/1.32.0/src/libinput.h#L1364-L1386). Read it on device add, allow a per-pad override and report a libinput fallback if calibration is unavailable. Use the same curve for pointing and three-finger dragging. Keep scroll, swipe, pinch and mouse events on their own paths.

**Acceptance.** Pass the VM drag suite. On a physical internal pad check fine pointing and dragging from rest, fast starts with first-frame motion when tapping is enabled, selection, tab and title-bar moves, Mod-drag and cross-app file drops with tap on and off. Require continuous motion, balanced buttons and zero workspace switches.

</details>

The native input guest ran the compositor as an unprivileged tty user on Linux 6.18.68 with VKMS at 1280x720, 60 Hz and scale 1. The guest observed 72 gain applications for 72 pad motions, seven balanced presses and releases, two text selections and one URI transfer. Removing the pad during another drag canceled it without a drop. Reload deferred changes during a grab. Output replug and VT resume presented fresh frames.

**S02.1** The regular VKMS guest originally stayed on tty1 after **Ctrl+Alt+F2**. With native switching and stock logind authorization it reached tty2, balanced the client’s modifier keys and accepted input again on tty1. The lock guest switched on the first chord from standby and returned to the same locker. In the trial guest, **Ctrl+Alt+F7** returned from a focused `foot` window without the launcher requesting the switch. The Framework return remains unverified.

**S02.1** Switching VTs immediately after replug could end the session while a frame was being submitted. DRM denied a page flip before libseat reported the switch. In the installed VKMS guest, three back-to-back replug and VT cycles now return to the original focused window at 1920x1080. A separate instrumented run recovered from two early revocations in 16 returns. The seat, login, desktop, lock and sleep guests passed. A missing disable still fails after one second; a renderer permission error is not a VT switch. Physical pad qualification remains open.

With motion pending, the patched library sent the press and movement in the same input frame that started a stock swipe. On fresh contact, libinput reset motion history and movement began on the next eligible sample. Tap-off and external-pad controls matched stock. The guest did not test a physical drop or four-finger navigation.

The [optional native smoke test](../README.md#optional-native-smoke-test-linux) repeats the display and profile checks on Linux in a spare login. On the Framework, use `arm --desktop --require-pad` for the workspace trial, then `yambaru-native-smoke desktop-verify` from the original desktop. A basic or older runner refuses this request without switching VTs. Only the operator can select desktop mode when arming. Machines without a pad can omit `--require-pad`.

For basic scanout, use `arm --require-pad`. In either mode, `run` requests one trial and `verify` requests two without requiring desktop mode. Trials run without sudo after arming. Each has a 45-second limit. A successful pair returns to the original desktop twice and leaves the same runner armed. There is no idle timeout.

The guest checks that a basic runner refuses `desktop-verify` without leaving the original login. In desktop mode it checks two trials with a focused `foot` window on a confirmed workspace across reloads. Require one `PASS desktop:` line in each report.

**S02.1** The [manual desktop trial](../README.md#manual-desktop-trial-linux) waits on a spare login without requesting a VT switch. The `yambaru-native-trial` guest observed no early display opens, trial runtime or foreground change, including cancellation beside a separate smoke socket. Manually leaving, quitting by keyboard with two stopped clients, and unplugging the only VKMS display each released the card and removed the trial login. The original Wayland login and socket survived. The automatic smoke guest still passed. This did not switch or qualify a physical VT.

**Interactive Framework trial.** The production build at `8e1779ff` ran unprivileged on a spare VT on the Framework Laptop 13 Pro (Linux 7.3.9, Intel `xe`). The internal `eDP-1` panel presented at 2880x1920 and 120 Hz. A temporary profile requested scale 1.5 and SDR. The displayed workspace reported the terminal as focused. Tap and native drag were enabled at 24 counts/mm. The compositor exited with status 0, the test login closed and the original niri login was active again. This did not measure link depth or establish how physical gestures felt.

**Framework desktop pair.** On the Framework Laptop 13 Pro, both `desktop-verify` trials passed with `--desktop --require-pad`. Each presented frames 1, 3, 4, 5 and 6 on Intel `xe` (`eDP-1`, 2880x1920 at 120 Hz, SDR/XR24), kept `foot` focused on the same workspace across reloads and returned to the original niri login. The pad reported 24 counts/mm and speed `0.1`. Native drag stayed enabled as tapping switched off and back on. The trials used a temporary profile, not the user's desktop configuration. They did not test physical gestures.

**Earlier basic scanout.** The packaged compositor ran as an unprivileged user on a separate VT under Linux 7.3.9. On Intel `xe`, `eDP-1` presented SDR/XR24 at 2880x1920, 120 Hz and scale 1. Completed frame IDs advanced from 1 to 23 with a `foot` client. The run returned to the original niri session and its nested client stayed connected.

The internal `PIXA3854:00 093A:1343 Touchpad` reported 24 units/mm from the device, Yambaru acceleration at speed `0.1` and native drag enabled. Two live reloads switched tapping off and back on. No physical pad motion or button presses occurred, so this checks the applied settings, not gesture behavior.

Two earlier Framework trials reported a missing pad. A captured snapshot showed `eDP-1` before the first flip with no pad listed. The runner now waits for a confirmed presentation and any required pad. The old controller refused `verify` without switching VTs. After an explicit `stop`, a request was refused while disarmed. The new controller was armed with `--require-pad`.

The first live `verify` timed out during tap-off and returned to niri without starting trial two. The cause is unknown. Two subsequent `verify` calls passed on the same login without further authentication, one with an independent snapshot reader and one without. All four trials presented frames 1, 2, 4, 6 and 7, focused `foot`, applied tap on/off/on and returned to the original niri desktop. The controller stayed armed without an idle timeout. Physical gestures remain untested.

The newer smoke test reports what was still pending at timeout: a fresh flip, client focus, the requested tap setting or its application to the pad. The basic scanout trials used the earlier controller. The new diagnostics passed the isolated Linux checks without changing the trial deadline.

The `yambaru-native-smoke` NixOS guest exercised both pad policies on VKMS:

- With `--require-pad`, a missing pad failed at the startup deadline. Disconnecting the caller during the next trial also returned to the original desktop. The same armed login then passed with a pad attached after the first flip and again with the pad already present. Each run confirmed five increasing frame IDs, focused `foot` and switched tapping on/off/on on the 31 counts/mm pad.
- Without `--require-pad`, the display-only trial focused `foot`, confirmed three increasing frame IDs and reported the absent touchpad as skipped.

In both modes the guest also ran `verify`. It observed two round trips between the same logins and checked the original active VT and Wayland socket. With a required pad missing, the failed pair made just one round trip. A concurrent request was refused. After an explicit `stop`, a fresh run was refused.

An independent guest run used `python3 -I -B tests/host/runner.py` from a read-only checkout on a different spare VT. The same unprivileged login handled two successful runs without sudo. These checks cover automation, not physical gestures or link depth.

## S03

**Rendering and buffer lifetime** | Passed | Graphics, Display, Session, Test infrastructure

- [x] **S03.1** Match devices, validate SHM and DMA-BUF imports, compose linear RGBA16F with a cursor and submit on the session thread.
- [x] **S03.2** Honor acquire points and retire each lease only after all readers and scanout uses finish, including failure paths.
- [x] **S03.3** Schedule per-output deadlines, coalesce unsent work and separate flip feedback from pacing.
- [x] **Exit** The renderer checks and `nix flake check -L` passed. Lavapipe completed 1,000 submissions from 250 shared DMA-BUF commits with exactly 250 final releases. Input, timers and the other output progressed during a stall. See [S10.1](#s10) for the single-thread baseline.

<details>
<summary>S03 requirements: Render and retire buffers correctly</summary>

**Implementors** Graphics with Display. **Needs** S00 to start offscreen, S01 for clients and S02 for the native flip. **Read** [ash](https://docs.rs/ash/latest/ash/), [Vulkan threading](https://docs.vulkan.org/guide/latest/threading.html), [Linux DMA-BUF](https://wayland.app/protocols/linux-dmabuf-v1), [DRM syncobj](https://wayland.app/protocols/linux-drm-syncobj-v1) and [presentation feedback](https://wayland.app/protocols/presentation-time).

**S03.1 - Compose.** Match DRM and Vulkan devices. Intersect formats and modifiers, validate plane offsets, strides and FD ownership. Import SHM and DMA-BUF. Record and submit on the session thread. Render in linear RGBA16F with a software cursor. Return the frame and fence.

**S03.2 - Retire.** Track leases by commit and consumer. Honor explicit acquire points or implicit synchronization. Release after the final GPU read and any active scanout. Drain superseded frames and failed submissions exactly once.

**S03.3 - Present.** Compio schedules per-output deadlines. Coalesce unsent frames. Defer busy outputs until a fence wake. Pass ready frames or fences to KMS. Retire previous scanout on flip and report presentation or discard separately from pacing.

**Acceptance.** Delay acquire, reuse across outputs and capture, destroy a client and fail a commit. Run 1,000 offscreen frames with Mesa Lavapipe and fake flips. Require zero early reads, duplicate releases or leaked leases. Stall one display and verify input, timers and the other display progress. Trace the single-thread baseline.

</details>

The Wayland guest exercised implicit synchronization and a separate producer's explicit fence while the consumer buffer was already readable. Delayed acquisition, client destruction, failed submissions and supersession produced no early reads, duplicate releases or leaked leases. The guest kernel could not identify separate exports of the same DRM timeline. The production timeline manager stayed hidden; a private fixture tested timeline points.

On Linux 7.3.9, five client presentation receipts matched real flips on two 1280x720, 60 Hz VKMS outputs. One continued presenting while the other disconnected and returned with a new identity. This verifies virtual scanout and submitted pixels, not a physical display link.

## S04

**Gate A: HDR, effects and SDR capture** | Software checks passed. RX 6900 XT skipped for the Framework run. | Graphics, Display, Session, Test infrastructure

- [x] **S04.1** Latch color, intent, alpha and damage with each buffer. Blend premultiplied linear BT.2020 with 203-nit SDR white.
- [x] **S04.2** Exclude private content before blur, effects and caching. Validate WGSL and map each output and SDR capture separately.
- [ ] **S04.3** On an authorized HDR setup, confirm an actual PQ flip and measure the active link independently. Require RGB at 10 or more bits per component, BT.2020, ST 2084 and type 1 metadata. Force a failed transition and verify a fresh SDR frame with restored connector settings. Skip the RX 6900 XT.
- [ ] **Exit** Pass the [S02 physical pad checks](#s02) on the Framework and the [mixed display procedure](../README.md#physical-hdr-and-mixed-displays-pending). Start with one PQ display, then add SDR output and SDR capture. Require editor white stable within one output code, distinct highlights below peak and clean fallback and recovery after reconnect.

<details>
<summary>S04 requirements: Prove native HDR with custom effects and SDR capture</summary>

**Implementors** Graphics and Display. **Needs** S02 and S03. **Read** RFC §5, [Wayland color management](https://wayland.app/protocols/color-management-v1), [color representation](https://wayland.app/protocols/color-representation-v1), [BT.2100](https://www.itu.int/rec/R-REC-BT.2100/en), [DRM/KMS](https://docs.kernel.org/gpu/drm-kms.html) and [atomic userspace API](https://docs.kernel.org/gpu/drm-uapi.html).

**S04.1 - Color.** Latch color, intent, alpha and damage with each buffer. Decode untagged sRGB and tagged PQ to linear BT.2020 D65. Handle encoded premultiplication before decoding and blend premultiplied linear RGB. Set one unit to 100 cd/m² and SDR white to 203 cd/m². Preserve highlights until target mapping.

**S04.2 - Effects.** Filter private surfaces and transients per destination before blur, sampling and caching. Verify a translucent panel and a local WGSL effect through [Naga](https://docs.rs/naga/latest/naga/). Tone-map, gamut-map, encode and dither once per target. Export SDR separately.

**S04.3 - Signal.** Prove the composed primary plane first. Test and commit the complete mode, planes, colorspace, PQ metadata and 10-bit path. Check actual link depth independently. After failure restore a working SDR frame, metadata and connector properties.

**Acceptance · Gate A.** Pass the S02 VM and physical trackpad checks. Run color and privacy fixtures offscreen against an independent CPU reference, then verify the real display path.

- **Math.** Before mapping or dithering, full-range PQ10 neutral inputs of 0, 100, 203, 400 and 1,000 cd/m² should encode to 0, 520, 594, 668 and 769 within one code. A half-opaque 203-nit patch over black yields 101.5 cd/m² before output mapping.

- **Privacy.** Change every pixel under a protected surface while the blur and animation run. With deterministic timing and dithering, the permitted capture stays identical. Confirm that enabling capture leaves the physical target’s render values unchanged.

- **Hardware.** Exercise one PQ display first, then a simultaneous SDR output and SDR capture. Compare an SDR editor patch before and after opening a tagged HDR client. Require stable SDR values within one output code under a fixed transform, visible highlight separation below the chosen peak and clean fallback after forced failure and reconnect.

</details>

The color and export checks and `nix flake check -L` passed. The independent CPU reference encoded 0, 100, 203, 400 and 1,000 nits as PQ10 codes 0, 520, 594, 668 and 769. Lavapipe preserved input codes 0 through 769 within one code. Before mapping, its half-opaque SDR white over black was within 0.1 nit of 101.5 nits.

With animation time and dithering fixed, changing protected pixels under blur left permitted captures byte-identical. Export left both display buffers unchanged. In the VKMS guest, `yambaru-patches` kept the editor at 244-245 in the 8-bit SDR PNG before, during and after the tagged PQ ramp. These are capture values, not panel measurements.

The complete atomic request passed simulated TEST_ONLY and commit checks. Injecting `ENOSPC` at either step required fresh SDR recovery. VKMS confirmed only SDR/XR24 flips, including after replug. Neither the framebuffer format nor `max bpc` proves link depth.

**S04.3** The KMS transaction tests checked that waking a PQ output resubmits metadata and a new framebuffer before enabling scanout. A rejected request or failed readback requires fresh SDR on that connector. If SDR wake fails too, the next acquisition starts black without repeating the failed PQ request. Another head can finish waking independently. `signal.settled` distinguishes a verified policy from the last visible frame. These are software checks, not a physical HDR result.

**S04.3** Live `mode` and `white_nits` changes now wait for outstanding rendering and a real flip on the affected output. In VKMS the old direct buffer received its own presentation feedback, stayed held until replacement and gave way to a verified SDR composition without changing the other display. Installed tests covered an unsupported HDR request, auto, adjusting only white, returning to SDR, rejected mixed settings, replug and VT return. A monitor stream stopped and a new one needed separate approval. Transaction tests covered accepted PQ, rejected modesets, failed readback and fixed-refresh recovery at the exact verified timing. No physical link was measured.

**S04.3** Keeping both clients mapped, a 203 to 400 to 203 nit reference-white change shifted the untagged editor from PQ10 code 594 to 668 and back. Tagged PQ samples stayed absolute. The SDR peer could export while the changed head awaited presentation and kept its last frame. In the VKMS guest the same live changes remapped the 100-nit patch in the SDR PNG from about 179 to 131 and back, with a stable editor and verified SDR/XR24 fallback. These are rendered codes, not panel readings.

**S04.3** The [offline link reader](../README.md#checking-recorded-link-readings) checks three pairs of saved `yam snapshot` reports against independently supplied RGB levels, timing, bit depth, colorimetry, transfer function and metadata. Its synthetic fixtures include full and limited range, a 6-bit SDR peer, mismatched displays, stale frames, missing measurements, unstable white and insufficient highlights. `yambaru-hdr-readings` does not collect or authenticate hardware evidence. The active link, real failure, reconnect and seat-resume checks remain open.

## S05

**Window membership and placement** | Available in the opt-in [desktop](../README.md#desktop-quickstart). [Gate A](#s04) remains open. | Policy

- [x] **S05.1** Combine homes and tags without duplicates. Preserve placements, empty tails and output affinity across hotplug.
- [x] **S05.2** Assign one visible controller, fit previews and defer transfers during grabs.
- [x] **S05.3** Solve scrolling and master-stack layouts with stable geometry, shared edges, floating and fullscreen states.
- [x] **S05.4** Separate requested and committed geometry. Hit-test presented content through delayed commits and scrolling.
- [ ] **Exit** After gate A, repeat the set-model and mixed-scale checks on the integrated desktop build.

<details>
<summary>S05 requirements: Give windows a home and project placements</summary>

**Implementor** Policy. **Needs** Gate A for integration. **Read** RFC §2, inventory §§1-3, [fractional scaling](https://wayland.app/protocols/fractional-scale-v1) and [viewporter](https://wayland.app/protocols/viewporter).

**S05.1 - Membership.** Union home windows with matching tags. Deduplicate by window ID and store placements by window/workspace pair. Apply hiding and minimization next. Keep move, share, hide and close separate.

- Maintain one empty tail per output. New home windows consume it. Names and saved subscriptions retain workspaces.

- Restore order and output affinity on replug, honoring manual moves. Preserve state across sleep and periods with zero displays.

**S05.2 - Control.** Keep the visible owner, then prefer visible home, recency and stable ID. Only the owner sets size, scale and color feedback. Fit previews to their slots. Consume both halves of the transfer click. Defer transfers during grabs. Report actual output membership.

**S05.3 - Layout.** Solve scrolling columns and master-stack from work area, constraints and prior state. Return geometry, clips, neighbors and drop targets. Restore widths, groups and scroll anchors per layout. Support floats, maximize and fullscreen. Round shared edges once.

**S05.4 - Configure.** Track requested size, serial and committed geometry separately. Hit-test the presented transform. Fit the last buffer through delayed commits and bound layout waits. Scrolling updates transforms. Popups follow the parent.

**Acceptance.** Compare generated actions with a set model. In the headless suite, delay a client commit across 100% and 150% scales. Transfer A→B→A, remove a tag and unplug the owner. Verify unique placements, at most one controller and stable geometry.

</details>

`nix develop -c cargo xtask workspaces` runs without a physical display or KVM. A 768-action replay checks membership, focus and ownership against an independent set model. Real XDG clients on private 100% and 150% outputs keep the last buffer visible through a delayed commit and transfer control from A to B and back. Removing a tag or unplugging the owner changes the input target without delivering an unmatched release.

**S05.1** [Window tags](../README.md#window-tags) and saved subscriptions can now be toggled from desktop shortcuts. The real-client navigation check used two case-sensitive names on one window, removed one match and retained the same visible controller. Removing the last match stopped input to the borrowed placement. Clearing the last saved subscription retired the empty workspace and restored the original home.

**S05.4** The headless checks compare displayed pixels and pointer coordinates after panning, cropping, changing scale or rotating a retained buffer. They also check popup visibility, floating and fullscreen restoration, and that a resize on one output cannot postpone another output's expired frame. In the virtual desktop, the cursor now stays on the visible tile while a new window waits for its first frame. The client receives focus only after its tile is presented.

**S05.3** [Master controls](../README.md#master-count-and-width) adjust the number of master tiles and the divider from a focused tile. Headless clients confirmed both sides of the boundary, including the odd pixel, and restored the prior scroll position. A clipped buffer could not become a blank master or leave an empty stack. Rejected Vulkan flips could not authorize navigation or a second resize. A moving divider blocked resizing a stationary tile, not a floating window. The installed desktop cycled the two client widths while both homes and the keyboard owner stayed fixed.

**S05.3** Super+M maximizes the focused window in the work area. Super+F toggles fullscreen on its controlling display. Leaving fullscreen restores the previous state, including maximized. Windows that open behind it cannot take focus or block the restore shortcut. The private desktop checks match XDG state to its configure serial and check displayed pixels, not just requested sizes.

Super+Shift+Space switches the focused window between floating and tiled. Its place in both layouts and its last floating bounds stay with that placement. Checks cover changing the work area, panning away, client size limits and dragging a corner before retiling.

## S06

**Navigation, input and animation** | Navigation and window styling available with `--native --desktop`. The private input method and window hooks remain test-only. | Session, Policy, Graphics

- [x] **S06.1** Pan or switch with four fingers. Open overview with an inward pinch or Super+O, browse with two fingers and confirm with Enter or a click. Escape cancels. Three fingers remain available for drag.
- [x] **S06.2** Expose workspace, tag, control and attention state without overlaying windows. Focus or reveal a neighbor, respect popup and modal grabs, and move, share, resize or pan with drag guides, edge scrolling and cancellation.
- [x] **S06.3** Remember XKB layouts globally or per window. Set repeat and shortcut cooldowns, respect shortcut inhibition and pair releases across reload and unplug. Apply typing suppression, natural scroll and handedness. Handle lid and tablet switches. Keep input method popups with the active editor.
- [x] **S06.4** Use the displayed window shape for painting and pointer input. Draw rounded corners, focus rings, shadows and opacity. Set transition timings or use reduced motion. Keep the last working effect when a replacement fails.
- [x] **S06.4** Show the committed fullscreen layout immediately, without compressing its contents. Verify keyboard and application requests, delayed commits, page reversals and failed flips.
- [x] **S06.4** Match niri's window and workspace timing from rest, including interrupted switches and restore.
- [ ] **S06.4** Check the feel of window motion and gesture landing on the Framework.
- [ ] **S06.5** Support a trusted input method in a normal login, not just the lab. Exercise composition, candidate placement and focus changes across scales. Revoke access on lock and verify recovery after provider exit.
- [ ] **S06.6** Bring backdrop blur and custom window effects to the desktop. Make transitions interruptible and configurable, preserve reduced motion, reject broken reloads and keep protected pixels out of effect inputs and exports.
- [x] **Exit** The integrated navigation checks passed mixed-scale transfers, cancelled gestures, modal grabs, IME focus, held keys across reload and unplug. In `yambaru-navigation-vm`, the completed four-finger swipe switched workspaces once. The cancelled swipe and three-finger file drag did not switch. This software result does not replace the [physical pad checks](#s02) or [Gate A](#s04).

<details>
<summary>S06 requirements: Make navigation, input and animation coherent</summary>

**Implementors** Session and Policy, with Graphics for animation. **Needs** S05. **Read** RFC §§2-3, [XDG activation](https://wayland.app/protocols/xdg-activation-v1), [text input](https://wayland.app/protocols/text-input-unstable-v3) and [input method](https://wayland.app/protocols/input-method-unstable-v2).

**S06.1 - Gestures.** Four fingers pan horizontally or switch workspaces vertically. Lock the axis after initial movement, track directly and settle on release. Roll back on cancellation. Four-finger pinch or Mod+O opens overview. Two fingers navigate there. Reserve three fingers for drag.

**S06.2 - Focus.** Keep workspace, tag and control status off the desktop. Show drop targets only during move and share operations. Support Mod-drag move, resize and pan, insertion guides, edge autoscroll and Escape. A drop moves home. Share adds a tag. Handle urgency, directional focus, modal chains and grab ownership.

**S06.3 - Devices.** Implement XKB, layout memory, repeat, cooldown, shortcut inhibition and paired releases across reload. Support touchpad suppression while typing, natural scroll, handedness and lid or tablet changes. Keep IME popups with the active placement.

**S06.4 - Scene.** Share transforms across paint and hit testing. Draw rounded clips, focus rings, linear shadows and opacity. Expand damage for blur. Support springs, reduced motion and bounded WGSL hooks. Retain the last good pipeline.

**Acceptance.** Replay cancelled gestures, mixed-scale drops, modal grabs, IME focus, held keys across reload and unplug. In the VM, verify a four-finger swipe changes workspace once and three-finger drag leaves it unchanged.

</details>

**S06.4** After unplug during a resize, the surviving display needs no extra animation frames. The headless check verifies that advancing animation time leaves only the withdrawn display's five-second Wayland cleanup timer, with its original deadline.

**S06.4** The original edge checks covered height, reversal, neighboring tiles and a half-pixel inset at 150%, but a solid window hid distortion inside it. On the [reference revision](references/Compositor-Motion.md), the first confirmed Vulkan frame after Super+F compressed an 80 px stripe to 40 px while the outer edges stayed 320 px apart. A client request did the same. Delaying the 640 px buffer until 33 ms put a 51 px stripe in a 405 px window. With no resize interpolation the stripe stayed 80 px.

**S06.4** A fullscreen response now gets its resting fit immediately. The same 80 px landmark stays 80 px across Super+F, a rejected presentation and the successful retry. A failed flip keeps the previous input boundary. A reply to the first fullscreen configure, latched on the departing workspace, keeps its width and regains full input on reversal even with another resize pending. Headless clients also verify a delayed reply during a workspace slide, a square letterbox, a half-pixel inset at 150% and a restore interrupted by closing or switching pages. An isolated DRM timeline held a synchronized child past the layout deadline. The last visible tile and its input stayed at the left edge until the fence signaled; the next frame showed the full 640 px layout.

**S06.4** The [enabled window profile](../README.md#window-scene-lab) now follows the [reference curves](references/Compositor-Motion.md) from rest. Window movement, resizing and restore use stiffness 800; workspace shortcuts and swipe landing use 1000. Opening and closing fade over 150 ms. Explicit durations, zero and reduced motion remain independent. A 480 px headless switch showed 436 px of the starting page at 16 ms and 255 px at 50 ms. Reversing at 100 ms before the next presentation kept that seam, then returned through 361 px. In the installed trial guest the real shortcuts changed VKMS pixels through intermediate frames in both directions and restored terminal focus. This does not qualify physical gesture feel.

**S06.4** Workspace shortcuts and swipes move both pages along the same edge. Reversals and interrupted swipes start from the last displayed positions, including a partially resized window. Headless clients check both axes, a 150% output, modal focus, a layout change on release and a third workspace requested before a flip. Vulkan readback checks the moving contents on both sides, pointer ownership and omission of the departing page from capture.

`nix develop -c cargo xtask navigation` runs real Wayland clients on private 100% and 150% outputs. The checks follow displayed pixels and input through axis lock, cancellation, overview, focus changes and unplug. A live preview can display a new buffer without taking control or receiving a frame callback.

**S06.1** Returning from the empty workspace in the installed guest now restores the original client’s keyboard focus with opening animations enabled. A real `wl_keyboard` observer received no enter on a fully transparent frame or a refused flip. The first visible presentation restored focus exactly once. Switching away before that presentation cancelled the return.

**S06.2** On private 100% and 150% outputs, subscribed workspaces left the client pixels unobstructed. Releasing a Share drag removed its drop targets without changing which view accepted input. Headless clients checked attention state, presentation mode, fullscreen and unlock. Vulkan checks covered the restored pixels with synchronization validation enabled. The offline config checker still rejected an invalid version before creating a session.

The placement checks compare drag guides with the final window size and position. Only the initiating button completes a drop. Escape cancels the drag, including edge scrolling. A move changes home. A Share drop adds the displayed tag without moving home. The checks cover narrow tag lists, client size limits and unplug during a focus change.

**S06.2** The Framework trial profile lacked column movement and numbered workspace keys. [Desktop shortcuts](../README.md#moving-columns-and-workspaces) now support those actions. Isolated clients exercise Super+Shift+Left/Right, U/I with Super or Super+Ctrl, vertical fallback, one-based selection and group moves across the empty tail. The prior U/I bindings already selected adjacent workspaces. They cannot advance past the only empty workspace. Physical retesting remains open.

**S06.2** Super+Shift+Page Up or Page Down moves the focused window's home to the adjacent workspace on its output and follows it. The order does not wrap. Tags stay attached. Keyboard and drag moves leave the window in place if another maximized or fullscreen window would hide it. Headless clients check key delivery after moving to a new workspace and back, including when a non-modal dialog is open.

The same private clients verify that a popup keeps input when a modal dialog opens. Closing the popup or clicking outside transfers focus directly to the dialog without sending the dismissal click to another window. A live application can request attention without taking focus. A request from a withdrawn window does neither.

The keyboard checks switch between US and German layouts, reload with AltGr latched and recover inhibited shortcuts with Super+Escape. Private clients compose Japanese text. Input method popups follow the controlling output and disappear on blur. A late frame cannot restore a detached popup. Edits for the previous editor never reach the new one.

**S06.3** Bind `move-to-previous-workspace` and `move-to-next-workspace` to a press, not a repeat or release. `yambaru-desktop-vm` checks home, focus and key delivery after moves in both directions. It also checks that a custom move shortcut and built-in navigation still work after a conflicting reload is rejected.

`toggle-floating`, `toggle-maximized` and `toggle-fullscreen` also require a fresh key press. `yambaru-desktop-vm` checks completed frames, client state and key delivery through maximize, fullscreen and restore to both floating and tiled layouts.

`nix build -L .#checks.x86_64-linux.yambaru-navigation-vm` uses a virtual touchpad and confirmed VKMS frames. Canceling a swipe kept the original workspace. Lifting after a second swipe switched once. A three-finger drag transferred one file URI without another switch. Both client pairs received two-finger pinches, but not the four-finger gestures or Escape used to close overview. These are guest results, not [physical touchpad qualification](#s02).

`nix build -L .#checks.x86_64-linux.yambaru-devices-vm` checks [input settings](../README.md#input-settings-in-the-devices-guest) on Linux. With typing suppression enabled, typing on the internal keyboard stopped touchpad motion. Typing on USB did not. The guest verified button reversal, wheel direction across reload, lid and tablet changes, and external input during tablet mode. Switching tablet mode off restored the internal keyboard and touchpad. Removing the active switch instead restored the pad. In that case the guest verified the keyboard after reconnecting it, not automatic keyboard recovery.

An unplug can deliver all key releases before the event node closes. In a VKMS guest the only keyboard holding F switched the layout when its descriptor still appeared live at 16 ms and hung up at 18 ms. The package and development shell use `nix/patches/libinput-key-reset.patch` to distinguish [kernel key resets](https://github.com/torvalds/linux/blob/v6.18/drivers/input/input.c#L674-L721) from typing. Retire this patch separately from the drag change when libinput exposes equivalent event provenance. Keep the original source and focus checks for ordinary releases.

`yambaru-devices-vm` exercises reset reports on a still-connected keyboard with one key, two keys and a second keyboard holding the same shortcut. It checks application key pairs, focus, layout and the next real shortcut with a cooldown. It also disconnects the original keyboard with and without a second holder and checks `yam snapshot` for fewer sources and `settled: true`. Normal releases must switch layouts both while idle and before a following key in the same report. Linux can also mark a full input buffer with `SYN_REPORT 1`. The guest checks that a normal batch of eight key-ups still fires its shortcut. Reports that large retain the descriptor checks because the reset marker is ambiguous.

The device guest passed both the deterministic reset controls and real guest keyboard removal. The installed package recognized the reset extension without a development environment. `yambaru-vm`, `yambaru-desktop-vm` and all 103 headless navigation cases passed as well.

The [window scene lab](../README.md#window-scene-lab) uses the last displayed frame for clicks, even during a resize. A click through a rounded corner reached the window underneath. Menus stayed usable beyond their parent. A client that delayed a resize on one output did not stall animation on the other. The waiting output resumed on a new buffer or fitted the old one at its deadline.

`nix build -L .#checks.x86_64-linux.yambaru-color` checks the scene on software Vulkan with SDR and PQ targets. It compares partial updates around moving windows and a blurred panel with a full redraw. The tests check that effects see only the permitted backdrop and that a rejected frame cannot move the input region.

`nix build -L .#checks.x86_64-linux.yambaru-export` checks six window-effect images in a VKMS guest. A malformed shader, unsupported control flow, an invalid duration and an out-of-range background rate each left the previous effect and keyboard repeat rate intact. A valid reload changed both and applied the new [hidden-window rate](#s10). These are software results, not physical HDR qualification.

## S07

**Gate B: installable desktop** | Opt-in preview. SDR by default, HDR by request per display. Keep the existing login as a fallback. | Services, Integration, Session

- [x] **S07.1** Validate TOML and Nix settings, resolve includes and reload rules atomically with rollback.
- [x] **S07.2** Package the session and CLI, status reporting, Waybar, portals, NixOS and Home Manager modules.
- [x] **S07.2** Recover the original login after a manual trial, including a stalled guest desktop. Check timed physical return on the Framework.
- [x] **S07.3** Provide panels, decorations, selection, restricted data control, output controls, idle handling and SDR screenshots.
- [x] **S07.4** Authorize privileged protocols and keep all outputs covered through hotplug and locker failure.
- [ ] **S07.5** Ship sensible desktop defaults. A new user should be able to launch apps, manage windows and workspaces, and exit safely without writing a config.
- [ ] **S07.6** Build a complete, opt-in onboarding wizard that introduces Yambaru through hands-on tasks using the user's actual bindings.
- [ ] **S07.7** Expose desktop actions through `yam` and IPC. Reuse shortcut policy, starting with focus, column movement, workspace travel and fullscreen. Authorize control separately from observation, reject stale targets and distinguish acceptance from presentation. Never synthesize device input or bypass lock, grabs or physical consent.
- [ ] **S07.8** Extend placement and appearance rules with title and app-ID patterns, including regular expressions. Define precedence, initial versus dynamic effects and interaction with manual moves. Verify late titles, remapping and atomic rollback on invalid rules.
- [ ] **S07.9** Apply per-monitor fractional scale, mode, rotation and mirror changes live. Test the whole configuration before switching, keep input on confirmed geometry and recover the last usable arrangement on rejection, failed presentation or unplug.
- [ ] **S07.10** Qualify a real Framework login through suspend and resume, docking and undocking with mixed scales, locker failure, VT return and reconnect. Verify keyboard, touchpad, display coverage and the original login after each transition. Keep guest-only recovery results separate.
- [ ] **Exit** Exercise login, rollback, reload under grab, slow subscribers, lock and recovery, hotplug and resume. Run the native demo.

<details>
<summary>S07 requirements: Install a safe login session</summary>

**Implementors** Services and Integration, with Session for privileged protocols. **Needs** S05 and S06. **Read** RFC §6, [layer shell](https://wayland.app/protocols/wlr-layer-shell-unstable-v1), [session lock](https://wayland.app/protocols/ext-session-lock-v1), [workspace](https://wayland.app/protocols/ext-workspace-v1) and [toplevel list](https://wayland.app/protocols/ext-foreign-toplevel-list-v1).

**S07.1 - Configuration.** Validate versioned TOML and matching Nix options, including per-pad drag, acceleration speed and resolution overrides. Resolve includes, reject cycles and apply atomically. Restore the last good revision on failure. Apply initial placement once, then reconcile dynamic privacy and appearance rules.

**S07.2 - Controls.** Package `yambaru` and `yam` together. Report the active acceleration source, speed, pad resolution, gestures, outputs, color, tags, focus, placements and fallback reasons. Supply Waybar JSON, shell clients, portal configuration, session entry, NixOS and Home Manager modules.

**S07.3 - Desktop.** Add decorations, panels, selection, restricted data control, output power, mode rollback, rotation and idle inhibition. Revalidate on resume. Export SDR screenshots by region, window or output.

**S07.4 - Lock.** Authorize privileged protocols through trusted session context. Revoke input and capture, invalidate cached previews and cover every display before confirming lock. Keep the cover through hotplug and locker failure.

**S07.5 - Default configuration.** Start from a clean login without a user file. Provide a working terminal and launcher, consistent shortcuts, readable window focus, motion and reduced motion, per-display scaling and usable mouse and touchpad settings. Keep diagnostics off. Publish an editable example matching the built-in defaults. Test both paths on a fresh account and preserve existing overrides on upgrade.

**S07.6 - Onboarding wizard.** After S07.5, let users explicitly start, skip, resume and replay a guided tour. Teach the scrolling layout by opening two apps, focusing, swapping, resizing, floating, toggling fullscreen and moving between workspaces and outputs. Cover gestures and keyboard alternatives, display setup, customizing shortcuts, validating and reloading config, recovery and safe exit. Show a preview before saving, preserve existing settings on cancel or failure, and test completion with both default and remapped bindings. Do not add a startup overlay.

**Acceptance · Gate B.** Exercise a clean login, invalid configuration, reload during a grab, a slow subscriber, lock during a popup, locker restart and unlock in the VM. Test hotplug and resume with simulated outputs and hardware. Verify rollback and complete lock coverage. Run the [target demo](../README.md#target-demo) on a native setup.

</details>

**S07.1** The [desktop profile](../README.md#desktop-quickstart) accepts startup programs and configurable shortcuts as literal argument lists. The private Wayland checks cover close requests, inhibited shortcuts, switching layouts, launching on an empty workspace and reloading during a held key. A release keeps its original command but loses permission to run if its input source is revoked.

Use `keyboard.extra_bindings` to add shortcuts to the desktop defaults or to an explicit `keyboard.bindings` list. An empty extra list clears only the additions. Home Manager accepts the same fields. `yambaru-session` checks generated profiles and rejects chords that conflict even in just one XKB layout.

The [desktop shortcuts](../README.md#desktop-shortcuts) include remappable floating, maximize and fullscreen actions. Generated profiles check all three and reject conflicts with Super+Shift+Space and with a shortcut in a secondary layout.

Profiles can [include other files](../README.md#optional-wayland-login). Later files override earlier files and local settings take precedence. Invalid changes, include cycles and changes to output scale reject the entire reload. The session checks exercise a 150% display and rollback after a broken include.

Before trying a login, [check the desktop settings](../README.md#check-desktop-settings) with `yambaru --check-config PATH` from the package you plan to use. The standard Nix package supports X11 but rejects monitor sharing. A build without XWayland support rejects `desktop.xwayland = true`. The check reads the profile and its includes without opening a display or running startup commands. `yambaru-session` checks a generated Home Manager profile before and after a missing include becomes available. A valid startup profile can still contain changes that require a restart.

A desktop started with a profile can opt in to [`yam reload`](../README.md#reload-desktop-settings) with `desktop.ipc_reload = true`. The session guest checks that the command is unavailable without a profile or opt-in, that a valid include updates the very next settings snapshot and that a bad include or a startup-only change leaves the last working settings in place. A `cancelled` result does not confirm rollback. `SIGHUP` works independently.

[Initial window placement](../README.md#initial-window-placement) matches the exact application ID when an independent window first maps. A rule can choose a display, request a fresh workspace or start the window floating. Existing windows stay where the user put them. The session guest checks that an accepted reload applies to the next window and a rejected update keeps the last working rules.

[Application appearance](../README.md#application-appearance) matches exact committed app IDs. A reload can restyle an open window and its previews without reapplying initial placement. Home Manager and TOML use `scene.window.rules`. An empty list clears inherited rules.

`cargo xtask navigation` checked the window and preview at 100% and 150% without new client buffers. `yambaru-session-vm` checked a stationary pointer on a terminal corner: changing the generated appearance let the pointer enter, conflicting rules were rejected, and restoring the include made it leave without changing keyboard focus. `yambaru-color` checked opacity and corner pixels on SDR and PQ, including recovery from a rejected frame. These are software checks, not Gate A or B hardware results.

The desktop can reload [protected application IDs](../README.md#output-color-and-protected-windows) for windows that are already open. A rejected update keeps the old protection. The session guest checks that `yam snapshot` omits the focused window's initial placement while it is protected and shows it again after `private_apps = []`.

**S07.2** The [manual trial](../README.md#manual-desktop-trial-linux) starts wpaperd and Waybar without a startup window. In the guest at 150%, removing each client independently changed VKMS scanout. Switching layout on the empty workspace updated the connector-specific `yam waybar` label and the displayed pixels, then **Super+Return** opened and focused `foot`.

**S07.2** On the Framework Laptop 13 Pro (Linux 7.3.9, Intel `xe`), the unprivileged trial waited on tty10 while the original niri login stayed active on tty1. After manual selection, `yam snapshot` confirmed a completed frame on `eDP-1` at 2880x1920, 120 Hz, 170% scale and SDR. Waybar, `yam` and wpaperd were running in the trial login. The compositor reported 116 and 120 FPS in two samples. These count presentations, not distinct application images or input latency. Link depth was not measured. The compositor exited with status 0. The trial login closed and the same niri session was active again on tty1.

**S07.2** A later trial on the same Framework, kernel and driver (requested scale 170%) left the operator unable to return from tty10. The operator restarted. The journal shows niri pausing and Yambaru processing keyboard and touchpad events 43 seconds later. It records neither a return to tty1 nor a kernel panic or GPU reset. Mode and link depth were not verified in that run. The cause of the apparent freeze is unresolved.

**S07.2** `yambaru-native-trial` on VKMS returned to the same Wayland login after keyboard quit, a killed or stopped compositor, the active time limit and display unplug. The test driver did not supply the return. The stopped compositor took about ten seconds to recover, including cleanup. Selecting a third VT left it active. Waiting longer than the active limit did not shorten the trial.

**S07.2** The guest also returned when cancellation arrived after Linux had selected the spare VT but logind still reported the original login. Removing the only keyboard with **Ctrl+Alt+F7** triggered a return even with the volume controls still connected. The native smoke guest passed separately.

**S07.2** The subsequent [timed trial](../README.md#manual-desktop-trial-linux) on the Framework Laptop 13 Pro (Intel Core Ultra Series 3, Linux 7.3.9, `xe`) presented Vulkan SDR XR24 on `eDP-1` at 2880x1920, 120 Hz, scale 1.7. Link depth was not reported. After 10 seconds on tty8, the operator returned automatically to the original unlocked tty1. niri reported the same mode and the user confirmed input via the desktop notification. This qualifies timed return, not a physical freeze or a forced GPU reset.

**S07.2** `nix build -L .#checks.x86_64-linux.yambaru-desktop-vm` exercises the normal package on VKMS as a regular user. It checks that a startup terminal opens once across VT changes and hotplug, a rejected reload keeps the working shortcut, and a failed launch doesn't prevent the next one. It also exercises navigation, three-finger drag and clean exit with a live terminal.

`yambaru-session` checks the opt-in NixOS entry and typed user settings. `yambaru-session-vm` starts the installed entry as a regular user with and without a profile. Neither check activates Home Manager or changes the Framework login.

The NixOS [monitor sharing option](../README.md#optional-screen-sharing) selects a separate package and a ScreenCast backend for Yambaru. It requires D-Bus, desktop portals, WirePlumber and a PipeWire server running version 1.6 or later. The session profile must opt in separately and keep a stop shortcut available in every keyboard layout.

[Desktop status](../README.md#desktop-status-and-waybar) separates the ordered workspace list from what each output actually displayed. `yam desktop --watch` sends complete snapshots, so a slow reader can skip intermediate revisions. `yam waybar` formats the confirmed view for a custom module.

[Standard workspace lists](../README.md#standard-workspace-lists) give trusted shell clients one read-only `ext-workspace-v1` group per output. The active flag uses the same presentation evidence as `yam desktop`. Workspace numbers follow list order and are not permanent identities.

`cargo xtask layer` checked late output binds, migration and return of a workspace on unplug and replug, urgency, child destruction and revocation on lock. In `yambaru-shell-vm`, Waybar received both active flag changes together on each switch to the empty workspace and back. Its custom `yam waybar` module still followed the layout. This completes the controls item, not the physical Gate B checks.

[Gesture and grab diagnostics](../README.md#gesture-and-grab-diagnostics) are available in explicit native snapshots. A gesture's route stays with its original finger count. The pointer owner can change during a press, for example when a file drag starts. Neither field identifies the receiving window.

`yambaru-vm` checked the handoff from a press to a file drag and the end of the grab. `yambaru-navigation-vm` compared a client pinch and active, cancelled and completed workspace swipes with the reported routes. `yambaru-lock-vm` checked that a gesture observed before manual lock disappeared on lock and stayed absent after authenticated unlock. These use virtual input, not the Framework touchpad.

**S07.3** `nix develop -c cargo xtask desktop` exercises clipboard and primary selection between Wayland clients, loss of focus, and negotiation of client-side decorations. Ordinary clients cannot use background data control.

The [optional clipboard manager](../README.md#optional-clipboard-manager) gets its own login connection. `cargo xtask desktop` checked both directions on both selections, stale offers, single-use sources, lock, loss and return of the last display, and manager exit. The layer, lock and cast checks passed without exposing data control to those clients. `yambaru-desktop-vm` compared the private and public registries, rejected a permission change on reload and counted one launch across VT changes and hotplug. The module, shell and lock checks passed too.

With no manager configured, `yambaru-apps-vm` waited for Firefox to confirm the full text selection on a local page and checked the exact UTF-8 text pasted into foot on another workspace. Firefox regained keyboard focus on its original workspace when foot closed. Both status feeds followed the switch back and the removal of each workspace as its last window closed.

[Trusted panels and notifications](../README.md#trusted-panels-and-notifications) are opt-in. `cargo xtask layer` checks reserved space, popup grabs, keyboard handoff and lock isolation. A click on a panel must not select an overview card underneath it. A menu dismissed while locked must not reappear on unlock. `yambaru-shell-vm` runs Waybar and mako, changes the layout, dismisses a notification by clicking it and checks that foot regains its space when the panel closes.

**S07.3** Fullscreen hides ordinary top panels on the controlling output. Overlay notifications and panels with exclusive keyboard access remain available. The headless checks cover a resize on another output and a fullscreen window with no drawable pixels. `yambaru-color` checks that a hidden panel's new buffer is presented only after a successful restore, even if the first display update fails. In `yambaru-shell-vm`, the pointer switches from Waybar to foot in fullscreen and back to the same panel on restore. A mako notification on Overlay stays clickable.

[Display timing](../README.md#display-timing) is a startup setting, not a live mode switch. In `yambaru-session-vm` the generated 60001 mHz request fell back to 60000 mHz. A 1920x1080 mode at 60 Hz survived a rejected reload, unplug and VT return. The same terminal retained focus and its output capture was 1920x1080. KMS tests covered rejected submissions, fallback failure and device loss. The native input, desktop, lock, multihead and export guests passed. Check the Framework panel separately.

[Display rotation](../README.md#display-rotation) uses counterclockwise quarter turns at startup. On private outputs, all three rotations kept the client under the pointer and its screenshot upright at 150%. The lock cover cleared the full physical frame without writing to row padding. The Vulkan check confirmed the portal cursor at the upright position and the physical cursor at its rotated position.

In `yambaru-session-vm`, a rotated 1920x1080 output at 150% reported 720x1280 logical pixels and saved a 1080x1920 PNG. A client verified the physical timing and transform. A rejected rotation reload, hotplug and VT return preserved terminal focus and the pointer reached the new bottom right. `yambaru-lock-vm` exercised the opposite quarter turn through lock, standby and authenticated unlock.

[Locked display standby](../README.md#locked-display-standby) is opt-in, independent of idle locking and reloadable. In the installed VKMS guests the display controller stopped scanning out without losing its mode or output identity. Keyboard and pointer wake restored the same locker. The desktop, session, multihead and export checks passed. This is display power management, not system suspend.

`cargo xtask idle` exercises idle notification and inhibition. An inhibitor must belong to visible content to postpone the optional idle lock.

[Presentation mode](../README.md#presentation-mode) is an explicit exception to automatic locking, with no default shortcut. `cargo xtask idle` checked two displays, the independent lifetime of an app's inhibitor, reload and loss of the last display. The Vulkan tests saw the reminder outside fullscreen but not in the screenshot. In `yambaru-lock-vm`, manual lock cleared the pause on both status feeds. PAM restored the application and the next idle lock still fired. The session, desktop, color, shell, sleep hook and sharing checks passed.

[Desktop screenshots](../README.md#desktop-screenshots) use Super+Shift+P (`screenshot-output`) for the active output and Super+Ctrl+P (`screenshot-window`) for the visible body of the focused window. Super+P (`screenshot`) lets you drag a region, click an outlined window or press Enter for the output under the pointer. C toggles the crosshair. The private PNG is temporary.

`yambaru-desktop-vm` decoded two mode-0600 sRGB PNGs of the same terminal. After a privacy reload only the opaque mask remained. Pixman and `yambaru-color` checked permitted pixels, cursor exclusion and refusal to publish after lock. The software fixture also covered replacing the output and restoring a previous privacy policy during encoding. `yambaru-session`, `yambaru-export` and `yambaru-cast-vm` passed with the shortcut installed.

For a window capture, both renderers excluded a second visible app behind rounded corners and translucent pixels. Pixman also checked 150% scale, denied a protected target and cancelled a pending save when the window moved. `yambaru-desktop-vm` matched the PNG to the floating client's dimensions and pixels before and after fullscreen. `yambaru-session` checked the remapped action.

The picker waits for its prompt to appear and keeps input away from apps until the prompt disappears. Pixman checked a click on the unfocused window, switching displays, reverse drags, clipping at 150%, cancelled input, lock and unplug. `yambaru-color` rejected a failed presentation and checked that the outline and instructions stayed out of the PNG pixels. `yambaru-desktop-vm` checked Escape, cursor inclusion, exact drag dimensions and delivery of the next ordinary keystroke. The installed session, lock and cast checks also passed. No physical display was used.

**S07.3** Both desktop and basic sessions accept [per-output HDR](../README.md#output-color-and-protected-windows). In Lavapipe a shared window kept 203-nit white within one PQ10 code of 594 on one head and kept its SDR preview on the other. Rejected PQ work did not publish color feedback. The new SDR frame contained the client's latest paint. A protected window was visible on the display but not in the PNG or monitor share. Returning to SDR wiped the stream and required a new grant. A failed lock cover needed a new flip on that output.

`yambaru-session` checked the generated profile. `yambaru-desktop-vm` honored an HDR request by reporting SDR/XR24 with `edid` on VKMS. `yambaru-session-vm` rejected a live change of policy without applying the accompanying keyboard or window rule changes. The lock and cast guests passed with `auto` and `hdr` respectively. `yambaru-color`, `yambaru-export` and `yambaru-multihead` passed. Only the software renderer exercised PQ. Physical signaling and the native demo remain open.

**S07.4** The VKMS fixture checks both sides of the idle-lock deadline with an isolated runtime. If a lock becomes due during a settings reload, the lock wins and the previous privacy policy remains in force. The check also runs without a login session.

**S07.4** The [session lock](../README.md#session-lock) needs a working swaylock PAM service. `cargo xtask lock` checks private locker admission, opaque coverage and input isolation. An ordinary application must stay connected when it processes a display announcement after a quick unplug and replug under lock. While locked, only a confirmed lock surface can receive keys. A black screen is not evidence that authentication is ready. While locked, both live status feeds must clear. Recovery must show the current workspace, not the view cached before locking. After a display reconnects, unlock and type without clicking. The same window must receive the input if it is still in control. Closing it while locked must not send keys to its neighbor.

`yambaru-lock-vm` exercises manual and idle locking, loss and return of a display, locker replacement and authenticated unlock in a disposable login. Check lock coverage and recovery on the physical Framework before relying on it. Do not assume suspend triggers locking.

**S07.4** `yambaru-lock-vm` also switched away from the locked login after replug. The inactive seat reported neither outputs nor input focus. The same private locker recovered on a new, covered output generation. Neither the desktop nor Waybar stream published the protected workspace. After authentication the original application received the next key. The headless lock checks covered a grabbed popup, two displays, locker loss and replacement. These results do not qualify a physical VT switch, sleep or resume.

**S07.4** `yambaru-lock-vm` unplugged a sleeping display and waited for a freshly covered replacement. A printable wake key did not enter the next successful PAM request. Both status feeds stayed redacted. `yambaru-sleep-vm` confirmed a second `yam lock` while the display was dark. The Vulkan fixture rejected a wake frame and verified that keyboard focus waited for the successful retry. These checks do not establish physical wake reliability.

[`yam lock`](../README.md#lock-command-and-optional-sleep-hook) waits for an opaque cover on every current display. Before relying on the optional hook, check that logind granted swayidle a sleep delay inhibitor. `yambaru-sleep-vm` checks this grant, a logind lock request and a second command while locked. It does not put the machine to sleep. A failed hook or an expired delay can leave a laptop unlocked on resume.

## S08

**Extended layouts and workflows** | Needs gate B, parallel with S09 | Policy, Session

- [x] **S08.1** Add strips, tabs, grids, monocle, recursive splits and height presets with stable restoration.
- [x] **S08.2** Add simulated fullscreen, minimize, sticky and always-on-top states and scratchpads with failed-launch recovery.
- [x] **S08.3** Add jump labels, scoped switching, hot corners, shortcut help, accessibility, modes, touch and pickers.
- [ ] **S08.4** Add floating snap groups and configurable placement. Restore independent bounds on detach and retile. Exercise workspace rearrangement with live previews, detachable columns and keyboard swaps beyond existing column moves.
- [ ] **S08.5** Support external layout engines without handing them focus or input authority. Validate returned geometry and fall back to the built-in layout on failure.
- [x] **Exit** Software checks passed for layout changes under client churn, failed and repeated launches, rapid scratchpad reversals, keyboard navigation, AT-SPI delivery and privacy changes during transitions. This does not qualify the physical device or close [Gate B](#s07).

<details>
<summary>S08 requirements: Extend layouts and window workflows</summary>

**Implementors** Policy with Session. **Needs** Gate B. **Read** Inventory §§1-8 and the S05 layout and S06 interaction fixtures.

**S08.1 - Layouts.** Add vertical strips, tabs, grids, monocle, recursive splits and height presets. Restore surviving members in layout order and insert newcomers once.

**S08.2 - Window states.** Add simulated fullscreen, minimize, sticky placements, always-on-top and scratchpads. Deduplicate launches and reclaim empty workspaces on launch failure.

**S08.3 - Navigation.** Add jump labels, scoped switching, optional hot corners, shortcut help, screen-reader feedback, modes, touchscreens and pickers. Respect privacy across blur and transitions.

**Acceptance.** Round-trip each layout while clients change. Test failed launches, rapid scratchpad toggles, keyboard navigation, accessibility and privacy changes mid-transition.

</details>

**S08.1** [Super+G](../README.md#desktop-quickstart) switches the keyboard workspace to a balanced grid and back. The grid remembers its own order. Geometry tests covered orientation changes, gaps, constrained sizes, a single remaining pixel, inactive orders, insertions, drops and float resize. Headless clients clicked a lower tile, typed into it and returned to master-stack while a shared copy stayed in scrolling columns on the other display.

`yambaru-session` checked replacement bindings and conflicts. In `yambaru-shell-vm` the live Waybar label changed from master-stack to grid and back. Its reserved height changed from 158 to 86 to 158 and foot presented each matching resize.

**S08.1** [Super+Shift+M](../README.md#desktop-quickstart) shows one tile at a time under floating windows. Super+Left and Super+Right wrap in tile order. Client tests covered hidden callbacks, a late first buffer, movement into a populated stack and a return through grid to master-stack. Rejected Vulkan frames did not publish the layout or transfer the keyboard. `yambaru-desktop-vm` matched each new owner to a full-sized frame with neither XDG expansion flag, then restored scrolling columns. `yambaru-shell-vm` confirmed Waybar and foot resized together in both directions.

**S08.1** [Keyboard grouping](../README.md#desktop-quickstart) stacks a tile below its left neighbor, then puts it back in a separate column. Checks covered offscreen rows, pending clients, hidden and shared windows, grabs, saved widths, layout changes and fitting both columns after panning. Headless clients checked both sides of the split. `yambaru-desktop-vm` confirmed both clients' new frames, keyboard delivery and unchanged workspace homes.

**S08.1** [Sizing shortcuts](../README.md#desktop-quickstart) cycle width and height, fit one column to the work area and restore automatic row sizing. Geometry cases covered automatic centering versus manual pan, sibling size limits, one-pixel clips, gaps, hidden rows, reordering and leaving a group. Headless clients checked the painted edges, including after a layout change. `yambaru-desktop-vm` matched both clients' new frames, focus and XDG states through a full cycle, fit and reset.

**S08.1** [Tabbed columns](../README.md#desktop-quickstart) show one member at a time and restore the previous row sizes. Headless clients checked hidden callbacks, hit testing and closing the selected window. With Vulkan, a rejected frame could not use the old split to transfer focus or publish a [new tab position](../README.md#desktop-status-and-waybar). Closing either side of an in-flight switch restored keyboard input on the surviving tab. `yambaru-desktop-vm` checked both clients' typing, focus and restored split frames. The installed profile, shell and lock checks passed.

**S08.1** [Super+V](../README.md#desktop-quickstart) scrolls bands vertically and splits them left to right. Checks covered independent saved tabs, sizes and pan, constrained arrow focus, mixed-output drags, overview arrows and [four-finger navigation](../README.md#workspace-lab-controls). Held and rejected Vulkan frames covered axis reversal, closing the outgoing tile and insertion after the confirmed owner. `yambaru-desktop-vm` checked focus, grouping, resizing and restoration against both clients' presented frames. The installed profile, shell, lock and navigation checks passed.

**S08.1** [Super+B](../README.md#desktop-quickstart) tiles the workspace in recursive splits. Checks covered nested drops, constrained dividers, stationary grabs, one-pixel clips, hidden branches and tab restoration. Vulkan tests checked clicks and arrows during rejected and animated rotations, plus insertion after a close or minimize. `yambaru-desktop-vm` rotated and resized both sides, moved focus and restored the previous band and homes. The installed profile, shell, lock and navigation checks passed.

**S08.1** [Layout restoration](../README.md#desktop-quickstart) was checked by closing a real Wayland window and mapping a different client, first in master-stack and then in a separate grid run. After returning, each layout kept both surviving windows and inserted the newcomer once. Software frames and hit tests agreed in both strips, the grid and the split tree. Monocle cycled in its own saved order. The horizontal strip returned to the second tab and restored its two-thirds height when untabbed.

**S08.2** [Super+H and Super+Shift+H](../README.md#desktop-quickstart) minimize a family across all shared views and restore the latest eligible window on the keyboard workspace. Client checks covered focusless restore, fullscreen, dialogs, shared displays, denied background requests, grabs and a profile without a restore chord. A rejected Vulkan frame did not return the keyboard to the window. `yam desktop` and Waybar distinguish minimized and offscreen windows.

`yambaru-session` checked the generated shortcuts. `yambaru-desktop-vm` restored the same foot window after a rejected keymap replacement, replug and VT return. The replacement succeeded after restore. Both that guest and `yambaru-navigation-vm` checked the cancelled and successful swipe against the current workspace generation and switch count. `yambaru-session-vm` also passed.

**S08.2** [Super+Shift+F](../README.md#desktop-quickstart) keeps an app fullscreen inside its tile or float. Headless clients checked repeated fullscreen requests, maximize, exit, input to a neighbor and unchanged panel pixels and clicks. Switching control to a shared copy did not carry the fullscreen state across displays. `yambaru-session` checked key conflicts. `yambaru-desktop-vm` matched presented client frames to the original tile and floating bounds, including a return from actual fullscreen.

**S08.2** [Super+T](../README.md#desktop-quickstart) pins a tile or float above ordinary and fullscreen windows on its workspace. Tests covered pin order, dragging over fullscreen, resizing, minimizing, rejoining a shared view and restoring keyboard focus when unpinning. Pixman showed the shell overlay above the pin. Vulkan showed the pin above fullscreen, then black lock covers and blocked exports even after a rejected flip. `yambaru-session` checked shortcuts, `yambaru-desktop-vm` matched the reported pin to the presented size and restored column, and `yambaru-lock-vm` restored input after manual and idle lock.

**S08.2** [Super+Shift+T](../README.md#desktop-quickstart) makes a window sticky on one display. Policy tests covered overlapping tags, hidden and minimized copies, independent floating bounds, moving a workspace, hotplug with identical display names and closing while detached. Headless clients switched and typed on the empty tail, removed the sticky copy and returned to the home tile. Vulkan rejected a switch without publishing the incoming copy or its keyboard focus. `yambaru-session`, `yambaru-desktop-vm` and `yambaru-navigation-vm` passed, including an installed non-home controller and restoration of the original workspace list.

**S08.2** [Super+Shift+Minus, Super+Minus and Super+Ctrl+Minus](../README.md#desktop-quickstart) store, summon and cycle scratchpads. The pool keeps original placements, tags and layouts, skips locally hidden copies and does not consume the empty tail. Tests cover switching, unplug, quick reversals, moving and resizing above fullscreen, a rejected Vulkan frame and lock coverage. `yambaru-desktop-vm` checks that the same foot window remains recoverable after a rejected reload, hides instead of minimizing and returns to its original workspace.

**S08.2** The `scratchpad` action launches a named window on demand. Only the first independent window on that launch's ordinary Wayland connection can claim the name. Repeated presses, a different app using the same ID, slow startup, lock and focus changes were checked. A timed-out launch kept the same empty workspace ID even during a repaint before the client was destroyed. `yambaru-session` checked aliases and conflicts across included profiles. `yambaru-desktop-vm` retried after a failed launch, held the next invocation before mapping, then checked the same foot process and window through repeated toggles, reload and closure. `yambaru-session-vm` and `yambaru-lock-vm` passed.

**S08.2** [Scratchpad toggles](../README.md#desktop-quickstart) can reverse the same pending dismissal. A real client lost focus while the old hide was on screen, regained it after a rejected recall and never handed the keyboard to the fallback window. A rejected Vulkan hide above fullscreen kept focus throughout. Holding Super across the recall did not type Minus, and a different named shortcut could still launch immediately after the transition. The desktop guest now waits for foot to acknowledge its restored height and present a new frame before testing a failed launch. Its retry and the navigation, devices, lock, login, apps and shell checks passed.

**S08.3** [Numbered overview cards](../README.md#workspace-lab-controls) keep their workspace numbers through a browse, including across workspace 10. Headless clients on two scales and Lavapipe checked the painted numbers, fast presses, source loss, stale and obscured frames, and keyboard and IME isolation. `yambaru-navigation-vm` and `yambaru-desktop-vm` checked each displayed selection, held number-row and keypad jumps in both directions, focus transfer and empty keyboard enter payloads. `yambaru-lock-vm` and `yambaru-cast-vm` passed.

**S08.3** [Scoped switching](../README.md#switch-recent-windows) follows recent focus across displays, within one display or workspace, or by committed application ID. Real clients checked reverse cycling, both Alt keys, inhibition, cancellation and paired key delivery. Two-head Pixman and Vulkan tests covered stale and rejected frames, failed signal readback, parked displays, unplug, grabs, lock, scratchpad rollback, disappearing targets and private captures. The installed desktop guest switched in both directions and kept focus on Escape and kernel reset. The session, device, lock, shell, cast and navigation checks also passed.

**S08.3** [Per-display overview corners](../README.md#overview-corners) are off by default. The installed desktop guest opened the configured corner, cancelled with Escape, stayed closed on clipped motion and ignored a new entry in fullscreen. Client tests checked the pointed 150% display, reload beneath a parked pointer, shortcut inhibition, grabs and simulated fullscreen. Seat tests covered scroll, presentation, device loss, lock, screenshot selection and last-head unplug. The generated Home Manager profiles, navigation and lock guests passed.

**S08.3** [Shortcut help](../README.md#shortcut-help) follows the effective XKB group and user labels. The desktop guest checked default and replacement keys, live reload and private editing. Client and native tests covered paired key delivery, inhibition, Escape, device loss, small outputs, lock and stop-sharing. Headless display frames showed the unfiltered, matching and empty lists. Validated Vulkan flips changed the displayed rows while the portal and export pixels stayed unchanged. Stale or rejected flips did not release typing. The module, device, lock, shell, cast and navigation checks also passed.

**S08.3** [Named shortcut modes](../README.md#named-shortcut-modes) use the current keyboard layout. Home Manager and native checks covered malformed names, aliases, nested choices and failed reloads. Headless and native tests covered unreadable or stale lists, held keys, device loss, unplug, lock and stop-sharing. Validated Vulkan flips changed only the local display, not portal or export pixels. The desktop guest cancelled a nested choice, then maximized and restored the focused client without sending it the mode keys.

**S08.3** [Screen-reader feedback](../README.md#screen-reader-feedback) is opt-in. The installed AT-SPI listener received anonymous focus, workspace, switcher, overview, help and nested mode announcements in order. Typing and filtering stayed silent. Private process tests covered a stalled bridge, revoked startup and failed launches. Native and validated Vulkan tests covered lock, output loss, clipped and rejected frames, and stale selections. The module, login and locked VT checks also passed. This verifies AT-SPI delivery, not spoken output. The installed lock guest also saw the registered AT-SPI application disappear on manual and idle lock, remain absent through a locked VT round trip, locker replacement and output reconnection, and return after each unlock. With a panel covering the jump numbers, validated Vulkan flips still announced the highlighted workspace. A number key did nothing. A rejected browse stayed silent until its replacement presented.

**S08.3** [Window selection](../README.md#pick-a-window) requires `desktop.ipc_pick` at login. The installed `yam pick-window` guest exercised cancellation, competing requests and peer loss, then returned only the selected window and placement keys while a different client kept keyboard focus. No file was created. Scale 1 and 1.5 virtual heads showed the two prompts and the unavailable state. Pixman and validated Vulkan covered protected targets and unconfirmed or stale frames. IPC tests covered deadlines, disconnects and interrupted delivery. The optional login rejected enabling selection on reload. The existing named scratchpad launch timed out once before the picker test. A diagnostic guest and a fresh run of the unchanged complete desktop guest both passed. The cause is unconfirmed.

**S08.3** [Color selection](../README.md#pick-a-color) has its own login permission. In the installed VKMS guest `yam pick-color` matched an independent sRGB PNG of translucent content. The reader announced the two prompts but not the color, and the guest checked cancellation, focus, event isolation and that no image remained. Login checks rejected both opt-ins on reload and tested each permission without the other. The software checks covered half-pixel rounding on a 1.5x rotated display and repaint after preview. Validated Vulkan checked the same private masking on SDR and virtual HDR, a refused preview flip and a late flip after revocation. The private chip and crosshair were inspected on virtual displays.

**S08.3** [Native touchscreen mapping](../README.md#touchscreen-mapping) follows the selected connector's scale and rotation. Real Wayland clients checked independent contacts across windows, layer menus, a modal popup, late and released bindings, rejected flips and cancellation on lock or output loss. In `yambaru-devices-vm`, two simultaneous contacts crossed without pointer events. A missing mapping muted new touches. Disconnect and kernel resets on single-touch and protocol A devices cancelled instead of completing taps. `yambaru-session-vm` checked path, name and hardware assignment precedence from login through reload. These are virtual devices, not a physical panel test.

**S08.3** [Touchscreen overview controls](../README.md#workspace-lab-controls) browse with two fingers, activate a tapped card on lift and reorder tiles within one card. Headless clients checked both directions, cancellation, overlapping panels and isolation from applications. Vulkan checks rejected taps after readback loss and drops through overlapping windows. They covered unmapping both before and after submission, plus inactive splits with unchanged pixels. In `yambaru-navigation-vm`, an emulated two-slot panel browsed to the second workspace and confirmed on a fresh tap. The device and desktop guests passed.

**S08.3** [Resize-edge double clicks](../README.md#workspace-lab-controls) fit and restore a column or reset row heights, with the axes reversed in a vertical strip. Real clients checked clipped edges, popups, interrupted pairs, device changes, a wrapping clock and application-owned clicks. Layout checks kept the keyboard owner visible through panning, letterboxing and late size constraints. A failed Vulkan frame broke the click pair. In `yambaru-desktop-vm` the width went from 853 to 1280 and back. Rows of 240 and 480 became two rows of 360. One run timed out waiting for the earlier named scratchpad launch. The unchanged guest passed on replay, as did the device and navigation guests.

**S08.3** [Protected windows](../README.md#output-color-and-protected-windows) stay masked until a public main-surface commit applies. On the desktop a fresh presentation is required too. A live change to a protected ID takes effect at once. The cast and color checks exercised an unrelated redraw, exact IDs with the same 255-byte prefix, motion halfway through a move, a delayed flip, a clipped parent, panel blur and an unread replacement buffer. Removing a child refitted its parent without accepting the pending configure or app ID. A rejected panel upload kept the old position but a new synchronized grandchild appeared. The wire, export, sharing and desktop guests passed.

**S08.3** [Signal exports](../README.md#one-shot-sdr-export) follow public windows and client overlays through readback and PNG publication. Real clients changed ID twice in one dispatch, replaced a window, detached and remapped a clipped cursor tree and lost pointer focus in overview. Full XRGB coverage, a black mask or full backdrop dimming excluded the window underneath. A single exposed pixel, a false opacity claim or a visible blur tap kept its permission necessary. The native encoder discarded an unnamed PNG after revocation and saved a subsequent request. The color check and wire, export, sharing and desktop guests passed.

**S08.3** [Desktop screenshots](../README.md#desktop-screenshots) and [monitor sharing](../README.md#optional-screen-sharing) reject a held frame if a contributing app briefly becomes private or takes a parent. Tests held a software copy on either side of a flip, a completed Vulkan readback and a PNG receipt. Revoked streams returned black without a timestamp. Crops checked one exposed pixel at a mask, crosshair, border and antialiased corner. Swapping between an opaque and transparent buffer without reporting damage changed both the pixels and the decision to stop sharing. The color check and sharing, desktop and export guests passed. The desktop guest timed out at the first named scratchpad launch and passed on an unchanged replay. See the stronger presentation check under S08.2.

**S08.3** [Color selection](../README.md#pick-a-color) also requires permission from every window that supplied the sampled pixel. In the Vulkan check, a translucent window stayed in front while the window behind it briefly changed to a private ID without committing a buffer. This cancelled the sample both before and after Enter, even when the public ID returned in the same dispatch. An ordinary rename preserved the preview. Software clients covered fresh consent after cancellation, repaint and a separate tile becoming private. The color check and the accessibility, desktop and sharing guests passed.

## S09

**Compatibility and authorized sharing** | Software checks passed. Gate B remains open. | Compatibility, Services

- [x] **S09.1** Associate rootless X11 surfaces in either order and preserve menu stacking, focus, selection, drag and privacy policy.
- [x] **S09.2** Bind SDR PipeWire streams to grants with bounded buffers, indicators, source switching and immediate revocation.
- [x] **S09.3** Authorize virtual devices and shortcuts separately, restrict targets and release held inputs on loss of access.
- [ ] **S09.4** Extend X11 interoperability beyond copy-only file URI drops. Verify other formats, negotiated moves, cancellation and text and pointer scaling across mixed-DPI displays.
- [ ] **S09.5** Simplify portal setup and support concurrent screen-share receivers with independent grants and revocation. Test browser and OBS sharing together, including lock and source loss.
- [x] **Exit** Test XWayland association, mixed scales and restart, then share, switch and revoke a tagged window through OBS or a browser.

<details>
<summary>S09 requirements: Connect X11 applications and authorized sharing</summary>

**Implementors** Compatibility and Services. **Needs** Gate B. Can run alongside S08. **Read** [XWayland shell](https://wayland.app/protocols/xwayland-shell-v1), [ScreenCast backend](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.impl.portal.ScreenCast.html), [PipeWire streams](https://docs.pipewire.org/page_streams.html) and [image copy capture](https://wayland.app/protocols/ext-image-copy-capture-v1).

**S09.1 - XWayland.** Associate rootless X11 and Wayland surfaces by serial in either order. Reuse focus, selection, privacy and drag policy. Preserve menu stacking and test mixed scales and restart. Route calloop dependencies through S01.4.

**S09.2 - Sharing.** Bind grants to source and lifetime. Provide bounded SDR PipeWire streams for windows and outputs, visible indicators, authorized source switching, redacted metadata and immediate blanking on loss or revocation.

**S09.3 - Remote control.** Authorize virtual devices and background shortcuts independently of screen sharing. Validate every request against the current grant, restrict its target and balance held inputs on revocation, lock or disconnect. Expose only the protocol versions covered by tests.

**Acceptance.** Exercise both association orders, menus and XWayland restart. Share a tagged window through OBS or a browser, switch outputs and revoke access. Verify blanking, bounded buffers and released inputs.

</details>

**S09.1** The [optional X11 bridge](../README.md#optional-x11-applications) starts on demand for ordinary desktop applications. `yambaru-x11-vm` exercises native and X11 applications at 150% in a disposable login. Before and after a bridge restart, two differently colored Tk menus changed the VKMS scanout over the same entry. Escape and keyboard selection each restored its original image and typing reached the entry. The guest pasted its selection into native foot, then pasted different text from that terminal back into the same X11 entry. Returning to foot restored its original keyboard focus. A locked login kept input out of a live X11 client.

**S09.1** The packaged bridge matches a committed Wayland surface and X11 window in either order, including before map. Its 21 in-process protocol checks cover delayed and repeated configuration, first buffers, callbacks, input regions, scale, keyboard leave on remap and teardown. The sync checks use protocol requests and test descriptors, not a physical GPU fence. The installed login passed with this bridge.

**S09.1** `yambaru-x11-mixed-vm` passed on Linux 7.3.9 with two VKMS outputs at 1280x720, 60 Hz, SDR/XR24. The same fullscreen Tk window, workspace and bridge survived unplug at 125%, selection on the 100% display and return to the original connector at 125%. Each step checked new image colors at the edges and inside, actual click coordinates and text entry. This does not give X11 applications independent per-monitor font DPI.

**S09.1** [Capture privacy](../README.md#output-color-and-protected-windows) uses the X11 class when both parts of `WM_CLASS` are present. The installed guest saw the original window with a case-shifted rule. Reloading the exact class masked the window before any new edits and after a local paste. A different class stayed visible after the bridge restarted.

**S09.1** `yambaru-x11-drag-vm` copies a URI list from a real GTK Wayland client into a GTK X11 client. The target checks the Copy action and exact bytes. Rejecting the drop or leaving the window reads no data. While a transfer is paused, a second drag cannot replace it. Closing the X server or hiding the destination cancels the source even if its helper remains alive. A new X server can copy again. Only `text/uri-list` up to 64 KiB is supported, not Move or arbitrary formats.

**S09.1** `yambaru-x11-to-wayland-vm` passes the same URI list from GTK on X11 into a native GTK window. Only the primary press in the source app can initiate a drag. A refusal and a release back over the source read no data. On X server exit the native target saw the drag leave before the physical release. A delayed X selection reply could not write to the next conversion. Copy feedback alone did not authorize an early drop. Each case ended without a grab or an unbalanced button. The packaged bridge passed 33 focused checks across association and drag handling.

**S09.2** [Monitor sharing](../README.md#optional-screen-sharing) requires approval for each new stream. `cargo xtask cast` checks client isolation and protected content. `yambaru-cast-vm` exercises cancellation, approval, PipeWire video, pause and resume on the same connection, disconnect, manual stop and locking in a disposable login.

Changing which applications are protected cancels both pending prompts and active streams. The installed guest required fresh approval and checked the new mask in PipeWire video. Reordering the IDs kept the same monitor selected without approving it. Repeating an ID preserved the same receiver and it received a new color update. Restoring the original protection ended the stream. Window numbers are labels, not authorization to reuse a previous choice.

**S09.2** The private Wayland connection can now bind a stream to one eligible window. The broker sees a window number and a temporary handle, not the title or app ID. The 12 real-client `cargo xtask cast` checks cover the public socket boundary, masking the unselected public neighbor, reusing retired handles or unused image sources and clearing a pending copy on revocation. Lavapipe checked both revocation after readback and a grant that survived cropping to just a child surface, then ended on a fully empty crop. The pinned color check exercised all 39 selected compositor cases with Vulkan validation.

**S09.2** The [installed chooser](../README.md#optional-screen-sharing) offers numbered application windows separately from monitors. The GTK dialog has its own display connection and no capture connection. It stays above a maximized or fullscreen window without replacing the source. `yambaru-window-cast-vm` tested no default choice in Monocle, Escape over both expansion modes, a mixed list, two public terminals with different colors and a new approval for the second terminal. Losing a listed window before approval, before Start or during video cancelled the corresponding request or stream. `yambaru-cast-vm` retained the monitor, pause, reload, lock and stop checks.

**S09.2** [Switch an active share](../README.md#switch-an-active-share) keeps the same receiver but requires fresh approval. In `yambaru-window-cast-vm` an existing receiver saw only black while choosing a second public terminal. A repeated shortcut and an approval with no selection left the prompt open. Approving changed the visible tile. A second switch while paused showed black on resume, and cancelling it closed the link. `yambaru-output-cast-vm` switched between two VKMS monitors with different terminal colors. Stop during a third choice removed the prompt and disconnected the receiver. A late compositor frame, a stalled broker and a prior switch key cannot resume an old grant or affect a new one.

**S09.2** In the offline `yambaru-browser-cast-vm`, Firefox requested display capture from a local page and received the tagged terminal through the normal browser and system permissions. The video contained that terminal but neither its neighbor nor the browser. The page observed black while the next decision was pending, then only the second terminal. After Stop, Firefox observed revocation and repainting both terminals sent no new colored frames. The PipeWire client also received `Closed` and could not reopen the old session after Stop or lock. The [installed sharing checks](../README.md#optional-screen-sharing) cover video only. The receiver has no keyboard or pointer authority.

**S09.3** [Background shortcuts](../README.md#background-shortcuts) require an explicit app and action, a separate stop binding and the requesting process's focused native window. `yambaru-shortcuts-vm` checks XDG GlobalShortcuts v1 with ScreenCast off. A second process showing the same ID cannot authorize the request. The receiver gets the configured press and release while another window has focus. Stop, a profile withdrawal and lock release a held action before closing. A new connection gets no previous grant. With both services enabled, `yambaru-portal-services-vm` checks release before closure after a shortcut broker crash and on logout, and keeps the grant through capture broker replacement. Headless tests cover physical modifiers held through modal exit, layout-specific captions, device removal, inhibition, ownership transfer, deferred keymap changes, delayed offers and a stalled receiver.

**S09.3** [Window assistance](../README.md#window-assistance) is a separate, default-off shortcut for one trusted local program and one public, focused Wayland toplevel. It permits navigation keys, limited relative motion and scrolling, not clicks, typing, focus changes or compositor commands. The private connection advertises a keymap seat and version 1 virtual keyboard and pointer managers. The installed `yambaru-assist-vm` checked the real child registry, partial chord, a case-only app ID mismatch, physical takeover, removing the binding and lock. Real headless clients checked held-key release before a focus change on the same connection, a pending map, source loss, a stalled helper, exit with an open socket, a crossed tile and shutdown. These checks do not establish general remote desktop support.

## S10

**Gate C: performance and gaming** | Profiling starts in S03. Final qualification needs S08 and S09. | Display, Graphics

- [ ] **S10.1** From S03, trace median and p99 input latency, CPU preparation, Vulkan recording and submission, GPU time and missed deadlines per output. Bound background frame rates. Repeat the scrolling, SDR capture and slow-subscriber workload on mixed-refresh HDR and SDR hardware. Trial a render thread only if traces justify it.
- [x] **S10.1** [Compare animation and presentation paths](references/Compositor-Motion.md) with niri 26.04 and Hyprland 0.57.2. Check time to first movement separately from sustained cadence. Full-frame history, resolve and readback costs still need same-device measurements.
- [x] **S10.1** [Automate a terminal and browser comparison](../README.md#compare-desktop-motion) on Yambaru, niri and Hyprland. Verify focus, column order, workspace travel and fullscreen on a physical 120 Hz panel.
- [ ] **S10.1** Remove avoidable first-frame waits on left focus, column swaps and workspace return without releasing real resize barriers. Verify both directions with static clients and delayed replies, then repeat the 120 Hz Framework comparison. Check full-window GPU redraws and uneven small updates in the [native trial](../README.md#native-presentation-rate). Count new Tern images separately from repeated flips and measure physical pointer and typing latency.
- [ ] **S10.1** Measure distinct visual changes and display completions across all three, not just primary framebuffer changes. Trace command dispatch, client configure and commit, GPU readiness and first confirmed flip for both directions and both target apps before changing the renderer.
- [x] **S10.2** Qualify direct scanout against composition. Add opt-in VRR, temperature controls and escapable pointer confinement.
- [ ] **S10.2** Broaden direct scanout beyond the current scale-1 SDR path where equivalent output can be proven. Check real fullscreen games, physical VRR, mixed refresh and immediate composition fallback during capture or overlays.
- [ ] **Exit** Attach timing distributions and the thread decision. Verify independent refresh, equivalent output, immediate fallback and safe retirement on physical displays.

<details>
<summary>S10 requirements: Qualify performance and gaming paths</summary>

**Implementors** Display and Graphics. **Needs** S08 and S09 for final qualification. **Read** RFC §§4-5 and the S03 retirement and S04 color fixtures.

**S10.1 - Profile.** From S03, measure median and p99 input latency, CPU frame preparation, Vulkan recording and submission, GPU time and missed deadlines per output. Repeat mixed-refresh HDR with SDR capture, scrolling and a slow subscriber. Bound background frame rates.

**Render thread decision.** Keep the inline renderer unless repeated traces attribute input delay or missed presentations to CPU rendering or driver stalls. Fix blocking waits first. Compare the same workload on the same hardware.

**Conditional trial.** Give one render thread bounded immutable plans and return tagged frames with fences. Keep policy, input and KMS on Compio. Retain the split only for repeatable latency or pacing gains that preserve buffer safety, color and privacy.

**S10.2 - Optimizations.** Require equivalent geometry, color, synchronization, cursor and privacy before direct scanout. Recompose atomically for capture, overlays, previews and effects. Add opt-in VRR, temperature controls and escapable pointer confinement.

**Acceptance · Gate C.** Compare with fully composited output. Verify independent refresh, immediate fallback, correct overlays and safe buffer retirement. Attach timing distributions and the rendering decision to the review.

</details>

**S10.1** [Per-output FPS](../README.md#frame-rate) uses confirmed native flips, independently of the nominal panel rate. The latest frame interval and active compositor backend are available in `yam snapshot`. Isolated Pixman and Vulkan tests check counter pixels, hiding and capture exclusion. The operator profile opts in; other profiles remain unchanged. The first trial had no frame-rate measurement.

**S10.1** The final copy for unrotated Vulkan outputs now covers changes since the idle buffer was last displayed, including the prior cursor position. Both buffers are initialized after a transition. A padded two-buffer test exercises SDR, PQ and empty updates. Isolated Lavapipe compares every pixel after cursor motion against a full resolve. This is not a Framework frame-rate or input latency measurement.

**S10.1** The [native presentation trial](../README.md#native-presentation-rate) runs a real Wayland SHM workload with the counter enabled and no user input. Collect consecutive presentation intervals for small and full redraws separately. Distinguish Vulkan presentation feedback from native Pixman callback timestamps at millisecond precision. Do not infer cadence from a startup counter, the advertised refresh rate or the number of commits. Keep physical input, DMA-BUF workloads and mixed refresh checks separate.

**Framework automated baseline.** The operator saw roughly 20 FPS with the [counter](../README.md#frame-rate) enabled. On the Laptop 13 Pro (Intel Core Ultra Series 3, Linux 7.3.9, `xe`, Mesa 26.3.2, Vulkan), the 2880x1920 120 Hz eDP-1 display used scale 1.7 and SDR XR24. The first sample during startup read 18 FPS. With `show_fps = true`, a 16x32 SHM change presented at 59.382 FPS (median 16,667 us, p99 25,000 us); a full window change at 60.000 FPS (median 16,666 us, p99 16,669 us). Both missed all 48 intervals against the 8.33 ms budget. The login returned to niri. These rates measure continuously updated windows, not an idle counter or Tern.

A separate diagnostic release traced a synthetic foot terminal on the same panel. Single-cell changes and larger redraws both repainted 1437x1920 pixels and flipped every second refresh. For single-cell changes the median upload was 2.79 ms, GPU execution 3.30 ms, submit-to-ready 3.90 ms including GPU execution, and display copy 2.67 ms. Mapping alone took 0.03 ms. The trace contained no physical input.

**S10.1** Reusing the KMS scanout mappings on the same Framework and workload cut median CPU write time for a 1440x1920 region from 3,207 to 1,302 us (separate diagnostic runs, 143 and 101 matching writes after ten warmup flips). A full client redraw still presented at 60 FPS. The installed VKMS runner measured both workloads at 60 FPS on its 1280x720 60 Hz Pixman output at scale 1.7. It refused the wrong mode before changing VTs, returned to the original login, released its devices and stopped. This guest result does not qualify physical timing.

**S10.1** The renderer now takes one guarded copy of visible SHM rows and reuses at most two retired coherent allocations of up to 32 MiB each. Reuse requires a complete new image. Failed or short reads never publish old pixels. The offscreen and wire checks cover retirement, an interrupted read, early release and a client rewriting and destroying its buffer. On the Framework release probe, median upload time was 1.02 ms over 52 full 1440x1920 updates after warmup, including the FPS counter.

**S10.1** Vulkan repaints use client damage only against the immediately preceding displayed content with matching identity, sampling and placement. Full-image comparisons passed for all eight buffer transforms, a 2/256-texel viewport source enlarged to 512 pixels and a rejected update followed by damage elsewhere. The color, wire, offscreen and multihead checks passed. The split-rotation input test also passed with a 28 ms stall between the first flip and the direction key; it drains any intermediate pose before checking the final tile positions. On the same panel, with the KMS and upload changes above, the 16x32 patch repainted 18x34 pixels when the counter was unchanged. Over 48 intervals per case the release client reached 115.200 FPS for small updates and 115.201 FPS for full ones. Each missed two intervals (both medians 8,333 us), down from 48. These are SHM results, not terminal latency.

**S10.1** An isolated Tern using the Framework GPU, no existing sessions or configuration and generated text reproduced 19.86 FPS on cell updates and 19.20 FPS on larger redraws in the mapping-only diagnostic. After the SHM and redraw changes, another run saw 36.33 and 25.56 FPS. A 1440x1921 linear DMA-BUF took a median 33.53 ms just to copy visible rows (47 samples), but cache synchronization took only 4 us. A fast SHM result did not catch this stall.

**S10.1** The [guarded native cadence trial](../README.md#native-presentation-rate) now accepts `--dmabuf /dev/dri/renderD128` alongside `arm --cadence --scale 1.7`. It checks device identity, actual transport, presentation source and a usable interval after an idle gap. On the same Framework, the matched GBM trial reproduced the slow path without Tern: 14.118 FPS small, 17.139 FPS full with 48 misses each, versus SHM 117.551 and 112.941 FPS. Both returned to niri. Native snapshots now include the presented DRM primary device numbers so same-named connectors on different cards can be distinguished. The runner checks the same card before and after both workloads, then acknowledges focus and frame timing before the client exits. A deliberately delayed Framework receipt (1.23 s) recovered the expired counter with two extra flips, outside the 48 intervals per workload. The installed VKMS trial passed at 60 Hz. Both transports restored tty1 on the Framework.

**S10.1** On x86-64 with SSE4.1, large aligned linear GPU buffers now use at most two isolated readers per renderer. A revoked page or timeout cannot publish partial pixels. The session keeps the read lease through child exit and cache synchronization, including when the client has gone away. Unavailable helpers and incompatible layouts retain the sealed kernel path. The Framework release trial measured 77.838 and 60.000 FPS (small and full, 48 intervals each). A separate trial with inherited auto-reaping safely used the kernel path at 14.242 and 19.786 FPS. Normal trials still miss refreshes.

**S10.1** Vulkan now reuses unchanged subsurface pixels. Frame callbacks and input-only changes still wait for a real flip. The GPU tests compare whole images, callback order and a clipped ancestor moving its child without moving either sampled edge. In an isolated Tern trace, all 82 unchanged frames previously repainted the 1440x1920 window. In a second trace, 39 of 89 needed no repaint and 50 updated only the FPS counter. For single-row and larger updates, new terminal textures reached the panel at 42.14 and 58.15 per second, up from 30.48 and 38.44. Total flips were 98.18 and 83.08 per second, including repeated images. Median linear buffer copy time was 2.47 ms (148 reads). These short synthetic traces do not measure typing latency.

**S10.1** With two Tern windows and one Zen window on the Framework at 170% scale, the operator observed roughly 50-60 FPS on the 120 Hz display. The trial felt faster than before but still slower than niri. Compare this workload separately from the two lighter presentation samples in [S07](#s07).

**S10.1** Native motion and queued redraws no longer wait for a software refresh timer after the matching display flip. In an isolated Vulkan queue test with a simulated 120 Hz clock, a flip 2 ms after the previous sample removed a 6.33 ms wait. That left 8.33 ms instead of 2 ms for the next frame. A stale flip did not release work, the independent 60 Hz output kept its deadline and a pending resize still blocked the affected output. The native trial, smoke, installed session, dual-output and navigation guests passed, including small and full redraws at scale 1.7 on VKMS. These checks do not measure the Framework workload.

**Framework repeat.** Three paired trials of the installed release used the same 120 Hz panel, scale 1.7, Vulkan, XR24 and visible FPS counter as the baseline. Each case used 48 consecutive `wp_presentation` intervals. The table gives the median of three results per column. All six trials returned to niri. The installed wire and offscreen checks passed.

| Client | Change | FPS | Median interval (us) | p99 (us) | Missed of 48 |
|---|---|---:|---:|---:|---:|
| SHM | 16x32 | 117.551 | 8,333 | 16,665 | 1 |
| SHM | Full window | 112.941 | 8,333 | 16,668 | 3 |
| Linear DMA-BUF | 16x32 | 81.127 | 8,336 | 16,670 | 23 |
| Linear DMA-BUF | Full window | 60.000 | 16,667 | 16,670 | 48 |

Small GPU updates varied from 67.765 to 102.857 FPS. Full GPU redraws still missed every other refresh. Keep S10.1 open for pacing, physical input latency and mixed-refresh HDR with capture.

**Framework retest.** On `e32f5118`, the Framework Laptop 13 Pro presented a focused terminal on `xe` eDP-1 with Vulkan at 2880x1920, 120 Hz and scale 1.7. The private profile enabled the counter. The operator reported roughly 20 FPS. The startup snapshot recorded 22 FPS and 16,668 microseconds between the last two flips. The latter is a single interval, not the window average. The session exited with status 0 and restored the original Wayland login. No sustained per-stage trace was captured.

**Framework frame-copy check.** The Framework Laptop 13 Pro reported a 120 Hz panel mode, not 120 completed frames per second. A separate offscreen check on Intel `xe` (Linux 7.3.9, Mesa 26.3.2) moved a synthetic cursor over a styled SDR window. The compositor repainted 28x24 pixels but copied the complete resolved image. The first compatible Vulkan memory type was coherent but uncached. A later compatible type was also host-cached.

After four warmups at 1440x960, changing only that memory choice cut the median CPU copy from 18.82 ms to 0.67 ms over 12 frames. GPU time stayed at 0.56 ms. The full render and copy missed an 8.33 ms budget on 12 of 12 frames before and none after. The fixed renderer at 2880x1920 took 3.19 ms median, 5.33 ms maximum, for 16 offscreen frames. Both cursor positions were checked. The destination was ordinary RAM, not a mapped scanout buffer. Confirm sustained desktop cadence separately on the panel, including the KMS copy and actual flip intervals.

**Physical retest.** The Framework ran `763f2591` on a separate VT with a temporary home and an operator-specific test profile. Intel `xe` reported `eDP-1` at 2880x1920, 120 Hz and scale 1.7. The workspace presented a focused terminal. The touchpad reported tapping and native drag enabled at 24 counts/mm. Yambaru exited with status 0 and returned to the original niri login. This run did not record per-flip timing or independently measure signal depth.

**S10.1 - Framework motion comparison.** The [foreground profile](../README.md#foreground-measurement-on-linux) ran Yambaru (Vulkan), niri 26.04 and Hyprland 0.57.2 in that order on a Framework Laptop 13 Pro (Intel Core Ultra Series 3, Linux 7.3.9, `xe`, `eDP-1`, 2880x1920 at 120 Hz, scale 1.7). Signal depth was not measured. Each used two private Tern 1.0.1 instances and a local Firefox 162.0 page. All 31 actions per compositor reached the expected focus and workspace. Firefox confirmed all three entries into fullscreen and three restores per compositor. The supervisor returned to the same niri login on tty1 with the original mode.

Each cell is **median ms to first observed primary framebuffer change / subsequent changes per second**. Timing starts at command dispatch, including IPC on the reference desktops. The rate pools valid intervals across repetitions of the same action, without measuring between repetitions. The workload uses each compositor's own scrolling layout. State changes can be queued ahead of scanout and include redraws of identical pixels. These are not presented FPS or input-to-photon delays.

| Action | Yambaru | niri | Hyprland |
|---|---:|---:|---:|
| Focus left | 81.65 / 90.57 | 13.62 / 119.06 | 15.59 / 116.11 |
| Focus right | 8.84 / 89.99 | 13.67 / 119.66 | 15.26 / 116.01 |
| Swap left | 80.80 / 111.36 | 10.48 / 105.87 | 14.76 / 119.83 |
| Swap right | 9.82 / 95.89 | 14.03 / 120.21 | 11.54 / 118.17 |
| Back to terminals | 80.73 / 61.40 | 9.07 / 121.02 | 16.16 / 97.94 |
| Back to Firefox | 78.37 / 110.11 | 13.63 / 120.30 | 13.54 / 119.97 |
| Enter fullscreen | 41.13 / 112.34 | 25.45 / 114.71 | 14.78 / 119.71 |
| Restore | 77.72 / 114.12 | 23.91 / 118.14 | 15.21 / 120.14 |

Both focus directions alternated between Tern and Firefox. Reliable first observations for left focus took 78-83 ms versus 8-10 ms for right focus. Returning to the terminals also had a long tail: 15.73 ms median and 125.13 ms p99 across 62 valid intervals. This does not isolate a cause. A slow observation invalidated five Yambaru first-change times (one focus left, one swap right, one return to the terminals, two restores) and 88 of 1,464 intervals. Only one restore onset remained. No reference samples needed those exclusions.

**S10.1 - Isolated comparison.** Four separate KVM guests each completed the same 31 actions with two Tern windows and Firefox at 1280x720, scale 1. Yambaru (Pixman), niri and Hyprland used virtio at 74.998 Hz. A separate Yambaru Vulkan control used Lavapipe and 60 Hz VKMS. An earlier control lost three CRC records during restore and was rejected. With headroom for scanout and bounded software rendering threads, every action changed the VKMS image, with no motion records lost. Guest rates are not physical display results.

**S10.1 baseline from S03.** KVM, validated Lavapipe, one session thread, four warm-up rounds, then 100 synthetic pointer samples and 100 client commits per output. Each output submitted 100 measured frames. Values are p50/p99 in microseconds. Input timestamps have millisecond resolution. GPU durations use Vulkan timestamp queries.

| Output | Input | Prepare | Record | Submit | GPU | Missed |
|---|---:|---:|---:|---:|---:|---:|
| 640x480, 60 Hz, 100% | 516/1026 | 18/36 | 286/363 | 74/118 | 2483/4057 | 0/100 |
| 960x720, 60 Hz, 150% | 515/994 | 17/40 | 104/307 | 27/320 | 4791/6637 | 0/100 |

A miss means more than one refresh elapsed from the scheduled repaint to the test controller's flip confirmation. Before the fence retry fix, both outputs missed 200/200 submitted frames on the same input workload. The frame counts differ, so this is not a GPU speedup measurement.

**Mixed load.** `nix build -L .#checks.x86_64-linux.yambaru-wire` ran two independently paced virtual outputs in KVM with Lavapipe and Vulkan synchronization validation. After four warmups, `mixed_load` recorded 100 synthetic input samples per output, 100 scrolls and nine SDR captures of the PQ scene. While the subscriber was behind, a separate snapshot request completed. The subscriber recovered on the same connection and received the next change. It saw two snapshots and 280 deltas in total.

Each measured frame had a GPU sample. Times are p50/p99 in microseconds. Misses use each output's own refresh period.

| Virtual output | Input | Prepare | Record | Submit | GPU | Missed |
|---|---:|---:|---:|---:|---:|---:|
| 640x480, 120 Hz, 100%, PQ | 439/1031 | 310/1948 | 274/443 | 58/106 | 5559/8925 | 150/191 |
| 960x720, 60 Hz, 150%, SDR | 548/2298 | 83/1998 | 189/396 | 45/954 | 8354/12049 | 18/145 |

Keep rendering on the session thread. The misses include software rendering and validation overhead. They do not establish that CPU rendering or driver stalls delayed input. Repeat on the same physical setup before deciding whether to trial a render thread. Neither the refresh rates nor PQ output here qualify a physical display.

**Background callbacks.** Hidden windows stay paused unless the [window scene lab](../README.md#hidden-window-callbacks) lists their exact app ID at 1 to 30 fps. In the VKMS guest a rejected 31 fps reload retained 5 fps (201 and 201 ms between callbacks). A valid reload applied 2 fps (502 and 503 ms). Both runs kept the same callback clock across hide and reveal. The hidden commits received no presentation feedback claiming they were on screen. The last commit was presented on return.

**S10.2** The [color checks](../README.md#color-qualification) cover warm, neutral and cool white on SDR and PQ targets. Channel gains never exceed one from 2000 to 10000 K. Pinned Lavapipe matched the optical reference for highlights and midtones, preserved neutral pixels exactly and kept captures unchanged. With no changes to the scene, returning from warm to neutral repainted the entire output and restored the original bytes. The checks do not qualify panel hardware. [Display temperature](../README.md#display-temperature) can change per connector on reload. With a 3000 K setting, the VKMS scanout checksum changed while the same PipeWire receiver saw full blue. After Stop, the output PNG kept that blue and masked the private tile. Removing the setting restored neutral. The optical tests also kept pending and completed exports valid across equivalent shader reloads. A cool setting survives rotation, a rejected mode change and VT return. Physical HDR qualification remains open.

**S10.2** Fullscreen color equivalence needs a code-preserving fallback. The usual SDR highlight roll-off changes some near-white codes. Isolated Vulkan checks compared every 8-bit value in each RGB channel, including full white, through a padded, offset XRGB image. The fallback ignores unused X bits, writes opaque pixels, leaves row padding untouched and does not offer an old linear image for reuse. Alpha, ten-bit and foreign textures are rejected. Filling all 32 frame slots and reusing one left all 31 retained images intact.

**S10.2** [Direct scanout](../README.md#direct-scanout) is opt-in per monitor for a single unobscured, opaque, linear XRGB8888 fullscreen DMA-BUF at native size on a neutral, unrotated, scale-1 SDR output. `yambaru-multihead` confirmed nine primary flips on VKMS. Both display checksums matched composition for marked white and black images. A delayed producer kept the old frame until acquisition. After the controller accepted a replacement, the client saw neither release of the old buffer nor presentation of the new one until its flip. An offset of 4096 bytes took the composited path with matching pixels. Cursor motion, the FPS overlay, a size mismatch and a warm display forced composition. A still export waited for the displayed replacement without another app commit.

**S10.2** A privacy reload and a live protected app-ID change each retired a static primary before capture. The local checksum stayed identical while every exported pixel was opaque black. Disabling the setting restored the same display codes, lock covered both heads and unplug released the primary while a fresh client presented on the original surviving generation. The wire guest checked ordered DRM timeline releases through a duplicate import, including an abandoned lower point. A rejected disable or vanished device node alone never proves reuse safe. Verified replacements and matching late flips retire old reads without reviving presentation feedback. An unresolved read can remain withheld through shutdown. Physical direct scanout, adaptive refresh and mixed-display qualification remain open under the stage exit.

**S10.2** [Variable refresh](../README.md#variable-refresh) is opt-in per output. Tests cover a presented fullscreen owner, rejected and pending frames, clipping, full and partial pinned-window occlusion, layer-shell overlays, overview and lock. The protocol client checks the shortest refresh interval with version 2 and zero with version 1, then a return to fixed timing. The atomic fixture verified independent PQ and refresh readbacks, rejected enables, a failed disable, standby, lost master and fixed recovery. An unverified frame withdraws pointer, keyboard and workspace authority on its own monitor. Help retains its typing barrier, and a share on another confirmed head survives a refresh-only discard and a stale recovery frame. An already submitted frame can finish while a stream opens, closes or switches without releasing any pixels before its own indicator. An old broker or privacy interval cannot validate a marked frame. A failed fixed restart stays parked until reconnect or a new seat, not an unrelated connector event. VKMS reported unsupported and continued presenting at fixed refresh after reload, hotplug and VT return. This does not prove VRR on the Framework or another physical display.

**S10.2** Super+Escape releases a locked or confined pointer with or without shortcut inhibition. A real Wayland client saw relative deltas but no absolute movement while locked. Requesting a new constraint could not bypass release before a new pointer enter. Clipping followed the original movement through scaled tiles, input holes and rounded corners. A single surface commit changed both masks without consuming an inactive one-shot. The client checks also covered held clicks under popups, fractional child edges, an exclusive panel and the nested seat’s modifier masks.

**Open regression check (S10.2).** The pinned WLCS `PointerConstraints.confined_pointer_movement_is_constrained` expects the last whole pixel (299) at the right and bottom edges of a 300-pixel surface. Yambaru reports the last in-bounds Wayland fixed-point coordinate (299 + 255/256). This also reproduces on `aea9f1b8`. The installed `yambaru-headless` check remains red on this case.

## S11

**Gate D: specialist features** | Needs gate C | Qualify each item independently

- [x] **S11.1** Policy: restore focus, slots and layouts across deck mode, grouped outputs, tiled scratch space and terminal replacement.
- [x] **S11.2** Session: verify magnification and tablet mappings across zoom, rotation, scaling and output removal.
- [x] **S11.3** Graphics: validate ICC transforms, independent mirrors and private virtual displays per target.
- [x] **S11.4** Display: exercise multi-GPU import or copy, asynchronous flips, DRM leases, revocation and session recovery.
- [ ] **Exit** Enable only tested device combinations, each with a verified fallback.

<details>
<summary>S11 requirements: Extend only the supported paths</summary>

**Needs** Gate C. **Read** The [specialist inventory rows](#feature-inventory-index) for S11, [DRM leasing](https://wayland.app/protocols/drm-lease-v1) and the S10 reference measurements. Validate each capability independently.

| Assignment | Implementation | Exit evidence |
|---|---|---|
| S11.1 · Policy | Deck layout, synchronized output groups, temporary tiled scratch workspace and explicit terminal-to-child replacement | Restore layouts, prior focus and the original terminal slot after child exit, a failed launch and hotplug. Ungrouped outputs remain independent. |
| S11.2 · Session | Magnification and tablet mapping to a fixed output, active output or placement | Verify coordinate round trips under zoom, rotation, scaling and output removal. |
| S11.3 · Graphics | Per-display ICC calibration, independent mirror targets and virtual displays with explicit refresh and permissions | Compare calibrated patches, isolate each target’s transform and prove that mirrored capture obeys its own privacy policy. |
| S11.4 · Display | Multi-GPU import or synchronized copy, optional asynchronous flips and leasing eligible non-desktop connectors | Exercise incompatible modifiers, copy fallback, lease revocation and full desktop recovery after session loss. |

**Acceptance · Gate D.** Enable each qualified feature for the device combinations that passed. Include a tested fallback for unavailable capabilities.

</details>

**S11.1** [Deck](../README.md#deck-layout) is opt-in. The headless desktop checked wrapped navigation and withheld frames behind the selected tab. The chosen tab kept the keyboard when another app arrived late, opened behind fullscreen or needed a resize before it could paint. Reconnecting an output restored keyboard delivery unless a client on the other display took over. The CPU fixture rejected a proposed switch before granting pointer or keyboard input. Under Vulkan, returning from master-stack waited for a successful flip, including after rejection or an unplug during the pending flip. A closing tab preserved the recovered keyboard owner. The installed Waybar guest changed the layout label and confirmed the corresponding panel reservation and terminal resize in both directions.

**S11.1** [Master controls](../README.md#master-count-and-width) also work in Deck. Promoting or demoting a selected tab kept its keyboard focus, even after a click on a retired tab or shared preview during a rejected flip. Hidden tabs received their frames only when visible. The installed guest alternated Deck and master-stack and recovered each divider independently.

**S11.1** [Grouped workspace switching](../README.md#grouped-workspace-switching) follows explicit keyboard, overview and swipe selections. Two headless clients switched in both directions across unequal lists. Cancelling a preview, applying a window rule and moving a window left the peer alone. Replacing the group map waited for the next selection. Confirming the current overview card resynchronized a populated peer without handing it the keyboard. A parked display kept its page across replug. Vulkan presented the outputs in opposite orders and rejected one flip in each direction. The initiating display could keep typing while the peer rejected clicks, shortcuts and hot corners until its frame arrived. The installed profile preserved literal connector names.

**S11.1** A [tiled scratch workspace](../README.md#tiled-scratch-workspace) kept its own layout and focused window without switching a grouped peer. The headless clients restored the home keyboard even after a sticky window took focus on scratch. The Vulkan fixture rejected flips in both directions and held the return frame while the outgoing client unmapped its root. In the installed desktop guest, an unused page disappeared on return. A populated page kept the same terminal, restored its original keyboard owner and returned home after the terminal exited. Affinity and pruning checks covered unplug, reclaim and deliberate workspace moves.

**S11.1** [Terminal replacement](../README.md#terminal-replacement) uses a direct Wayland connection per command. Wire clients exercised reversed first maps, immediate retry, timeout, cancellation and process exit while a helper retained the socket. A cancelled sibling kept its own placement rule without taking focus. A rejected return kept old tiles and dialog edges inert. Automatic promotion on another display waited for its own confirmed frame, including after a previous transfer back. After both displays reconnected, the secondary display waited for the home frame unless rollback parked the home or it disconnected again. Either app could exit before the first flip or while unplugged without overriding a later keyboard choice. Layout checks covered manual pan, overlapping floats, stacked rows, maximize history and a rejected Deck viewer. Vulkan checked both flip directions and the adjacent tile. Two Foot clients in the desktop guest checked widths of 853 and 427 pixels and pointer hits across launch failure, hotplug, VT return and viewer exit. The installed login launched a viewer from generated settings and returned typing to the original terminal.

**S11.2** [Drawing tablets](../README.md#drawing-tablets) can target a connector, the display with keyboard focus or the visible content of the focused window. Headless tablet-v2 clients checked independent tool lifetimes, pressure and tilt, cursor hotspots, popup changes under a stationary pen and hover on a rotated 150% display. A mouse click or strip pan cancelled a held stroke even when both button edges arrived together. Focus loss, lock and unplug also ended delivery. The device guest checked tip focus, barrel clicks, reload and balanced removal with a virtual USB pen. In the installed session, a missing connector stayed silent, then a reload delivered pressure to the focused app. Physical tablet behavior remains unverified.

**S11.2** [Desktop magnification](../README.md#desktop-magnification) follows the pointer or, on a keyboard-only seat, the display with keyboard focus. A held pen stayed on its first client while the magnified picture crossed the tile boundary. Tests checked its first displayed cursor, pressure, a rotated 150% display and unplug. With two Vulkan outputs, a failed flip left the previous touch map active. The new display waited for the old zoom to retire, including when an on-demand panel handed back the keyboard without closing. The lock and sharing indicator remained visible at 1x. Screenshots and monitor video kept the full scene. In the installed guest, touchscreen input followed 2x, 4x, 2x and reset to 1x. These are software and virtual-device results.

**S11.3** [Display ICC profiles](../README.md#display-icc-profiles) are opt-in for each SDR monitor. The CPU and Vulkan fixtures covered mixed primaries, dark steps, flat channel responses and calibrated SDR recovery after HDR. The optical reference adapts the source primaries to the ICC white independently. Hotplug restored the profile by connector. A rejected flip or reload kept the last displayed transform. Enabling and removing a profile left the screenshot and stream transforms alone. The VKMS guest compared scanout on both heads, including the first composed frame when an export displaced a direct primary. The installed session checked literal paths and rollback after a bad replacement. These results use synthetic profiles, not a measured Framework panel.

**S11.3** [Presentation mirrors](../README.md#presentation-mirrors) show the owner’s public workspace, not another interactive desktop. The software and Vulkan checks isolated live captures, hid cursors and previews, and reloaded one projector’s exclusions while a second projector was behind. A late copy survived a public restack but lost permission after a lock, change of owner, protected app ID or overview. The software copy survived a declined submission. On dual VKMS, Pixman and Lavapipe exposed one output to clients. Scanout checksums isolated the two color transforms and confirmed black after unplug and during lock, including with only the projector connected. The PQ checks used a synthetic target.

**S11.3** [Private virtual displays](../README.md#private-virtual-displays) expose one output per headless session. Two simultaneous desktops reported 640x480 at 59.94 Hz and 320x240 at 10 Hz. Only the opted-in session saved a still. Both consecutive PNGs matched every pixel of the requesting session and omitted the pointer. The other session kept delivering frame callbacks without publishing any files. Tests also covered a late draw, activation before readiness, lock and policy changes, mode bounds and fixture isolation. These results do not measure panel refresh.

**S11.4** [Asynchronous flips](../README.md#asynchronous-flips) require a per-output opt-in, fixed refresh and the exact committed client hint. The controller fixtures exercised both asynchronous ioctls, a refused test or real commit followed by synchronous scanout of the same buffer, authorization loss without a retry, and stale completion events. An asynchronous completion supplied an estimated timestamp without a retrace claim. Only that display lost its measured frame rate. Wire clients checked delayed and synchronized updates, object destruction and duplicate rejection. The installed profile rejected a conflicting reload. Dual VKMS preserved synchronized direct scanout and composition fallback. A physical asynchronous flip remains unverified.

**S11.4** [Render on another GPU](../README.md#render-on-another-gpu) is a startup preference. A missing render node and an accessible VGEM node without a matching Vulkan device both produced the requested-node diagnostic and a working Pixman desktop. The dual VKMS fixture rejected an incompatible modifier. A real VGEM fence held the previous direct frame until acquisition; Lavapipe then composed a nonzero-offset source and the released storage was repainted before readout. Both CRTC checksums matched the expected images. Wire tests distinguish empty from synchronized child commits and import timelines through display-only loss. An accepted physical second GPU and its reconnect remain unverified.

**S11.4** [DRM leasing](../README.md#drm-leasing) is off by default. Opting in without an eligible connector published no lease device in the installed login. The `yambaru-multihead` guest supplied only the non-desktop classification that VKMS lacks. A client received its own unauthenticated discovery file and a real kernel lease with exactly one connector, CRTC and primary plane. It set a mode and scanned out its own framebuffer. The guest checked cancellation, all three protocol errors, stale requests across lock and replug, and refusal of a private locker even with the exact global name.

**S11.4** Lease destruction, socket disconnect, closing only the lease file, unplug and lock stopped scanout. The guest VT switch exercised early loss of master: Linux denied a modeset while the old image was still attached. At the first reoffer the retained file had no leased objects and the CRTC had neither mode nor framebuffer. The same desktop surface presented new colors across replug, VT return, standby and unlock. Controller tests cover disjoint multi-connector requests, connector ID reuse, EDID changes and failed cleanup. Physical headset detection, multi-connector kernel leasing, a real second GPU and physical asynchronous flips remain unverified.

## Deferred scope

L01-L15 follow the row order in [later goals](references/Wayland-Feature-Plan.md#later-goals). L01, L02, L04, L09 and L13 are now tracked in [S08](#s08). The remaining items stay deferred.

| Area | Later goals |
|---|---|
| Rearrangement | L03 bookmark jumps while moving, L05 temporary fullscreen workspaces |
| Persistence and viewing | L06 parked applications, L10 live miniature views, L15 remote application reconnection |
| Graphics and diagnostics | L07 per-app color grading, L08 hardware overlay planes, L11 relative app scaling, L12 frame inspector |
| Shell | L14 notification deferral while typing |

**Scope.** Use the overview and switcher for navigation, and the flake for packaging. The extra carousel and distribution-specific package are excluded.

## Feature inventory index

Count feature rows from one within each section of the feature plan. For example, §5 (1-3, 12) covers the three drag rows and per-device configuration. S00.4 defines the acceleration curve and S02.4 connects it to libinput.

| Stage | Rows | Inventory section and row numbers |
|---|---:|---|
| S00 | 1 | §11 (1) |
| S01 | 1 | §12 (1) |
| S02 | 8 | §5 (1-3, 12) · §9 (1-2) · §12 (4, 6) |
| S03 | 3 | §5 (15) · §9 (8) · §12 (8) |
| S04 | 5 | §8 (6, 12) · §9 (9-10) · §10 (7) |
| S05 | 25 | §1 (1-2, 4, 6, 11-12, 14-16) · §2 (1-8, 10-11) · §3 (1-3, 12-13) · §9 (3) |
| S06 | 28 | §3 (14-15) · §4 (1-3) · §5 (4-8, 10-11) · §6 (1-4, 7-9, 12-13) · §8 (1, 3-5, 8, 10-11) |
| S07 | 29 | §6 (10) · §7 (1-7, 10) · §8 (9) · §9 (14, 18) · §10 (3) · §11 (2-10, 12-14) · §12 (2-3, 7, 9) |
| S08 | 27 | §1 (3, 5, 7, 9-10, 13) · §3 (4-9) · §4 (4, 6-7, 9-10) · §5 (9, 13) · §6 (5-6) · §7 (8-9) · §8 (2, 7, 13) · §11 (11) |
| S09 | 9 | §6 (11) · §10 (1-2, 4-6, 8, 10) · §12 (5) |
| S10 | 5 | §9 (5-6, 12, 16-17) |
| S11 | 12 | §1 (8) · §2 (9) · §3 (10-11) · §4 (8) · §5 (14) · §9 (4, 7, 11, 13, 15) · §10 (9) |
| Excluded | 2 | §4 (5) · §11 (15) |
| **Total** | **155** | **153 assigned and 2 excluded** |
