# Yambaru delivery checklist

The local `docs/HANDOFF.md` defines the requirements and test fixtures. The [changelog](../CHANGELOG.md) records what landed under the same item IDs. Check an item after review, integration and its checks. Keep the stage exit open until its evidence is available, including any required hardware runs.

## S00

**Build and contracts** | Passed | Integration, Session, Test infrastructure

- [x] **S00.1** Pin the default devshell and both lockfiles. Use nightly rustfmt for the Rust 2024 style profile with a stable compiler. Inherit shared dependencies from the workspace and retain per-crate features. Scope the three-finger drag patch to Yambaru and verify the packaged binary loads it.
- [x] **S00.2** Provide build, runtime and guest dependencies. Probe input, color protocols, DMA-BUF import, fences and KMS properties, reporting required shims.
- [x] **S00.3** Wire the Rust workspace, CI and `cargo xtask` to seeded replay, a manual clock, XDG clients, simulated outputs, delayed GPU completion and a bootable VM.
- [x] **S00.4** Apply analytic gain once per pad to timestamped raw motion. Test fractional motion, both joins, the tail, calibration and history resets.
- [x] **Exit** `nix develop -c cargo xtask verify S00` reproduced seed 721 twice. Equivalent motion matched at two resolutions. `nix flake check -L` booted a KVM guest with VKMS and an internal 31 units/mm pad reporting native drag support.

Physical drag and fast-start tests belong to S02. The VM confirmed device recognition only.

## S01

**Wayland and IPC on Compio** | Passed | Session, Services, Test infrastructure

- [x] **S01.1** Run headless and nested XDG/SHM sessions with seats, popups, subsurfaces, callbacks and relative motion, including pointer lock.
- [x] **S01.2** Add `yam version`, `snapshot`, `subscribe` and `test-action` over authenticated, bounded Unix socket IPC.
- [x] **S01.3** Order snapshots and deltas by revision, resync gaps and settle all admitted requests on failure or shutdown.
- [x] **S01.4** Direct Compio readiness passed on io_uring and polling, including quiet timers, heavy traffic, shutdown and descriptor cleanup. No calloop adapter was needed.
- [x] **Exit** `cargo xtask verify S01` mapped, resized and closed two headless clients and two nested `foot` clients. With 24 IPC clients, input and timers progressed and each accepted action yielded one matching event. Separate shutdown tests confirmed that all admitted requests settled.

The 108 selected WLCS cases passed with test-only fixes to the pinned 1.8.1 fixtures for XDG commits, stacking assertions and release-build file sizing. This is not a pass against unmodified upstream WLCS.

On the Framework Laptop 13 Pro, the packaged nested session on niri 26.04 displayed `foot`. `yam test-action` advanced the revision from 0 to 1 and `yam snapshot` confirmed it. The nested regression covers legacy keymaps without a trailing NUL and malformed maps.

## S02

**Native display and trackpad** | VM and Framework native smoke test passed. Physical gestures pending. | Display, Session, Test infrastructure

- [x] **S02.1** Acquire the seat and present SDR on VKMS and DRM. Handle suspend, unplug, zero outputs, resume and replug.
- [x] **S02.2** Enable native three-finger drag per pad and route grabs, moves and serial-validated URI transfers through normal pointer input.
- [x] **S02.3** Deliver the first fast drag frame, preserve tap and recontact semantics, reserve four fingers and balance buttons on interruption.
- [x] **S02.4** Calibrate both axes from X resolution, filter pointing and dragging before clipping, and report calibration fallback.
- [ ] **Exit** On a physical internal pad with tapping enabled, verify that a fast three-finger drag delivers its first motion in the press frame. With tapping both on and off, check fine pointing and dragging from rest, selection, tab and title-bar moves, Mod-drag and cross-app file drops. Require continuous motion, balanced buttons and no unintended workspace switches.

`cargo xtask verify S02` ran the compositor as an unprivileged tty user on Linux 6.18.68 with VKMS at 1280x720, 60 Hz and scale 1. The guest observed 72 gain applications for 72 pad motions, seven balanced presses and releases, two text selections and one URI transfer. Removing the pad during another drag canceled it without a drop. Reload deferred changes during a grab. Output replug and VT resume presented fresh frames.

With motion pending, the patched library sent the press and movement in the same input frame that started a stock swipe. On fresh contact, libinput reset motion history and movement began on the next eligible sample. Tap-off and external-pad controls matched stock. The guest did not test a physical drop or four-finger navigation.

The [optional native smoke test](../README.md#optional-native-smoke-test-linux) repeats the display and profile checks on Linux in a spare login. On the Framework, use `arm --require-pad`. Other machines can run the display check alone if no pad is present. After arming, `yambaru-native-smoke run` needs no sudo. The runner stays armed until `yambaru-native-smoke stop` or reboot. The 45-second limit applies to each trial, not idle time.

The Framework Laptop 13 Pro ran the packaged compositor as an unprivileged user on a separate VT under Linux 7.3.9. On Intel `xe`, `eDP-1` presented SDR/XR24 at 2880x1920, 120 Hz and scale 1. Completed frame IDs advanced from 1 to 23 with a `foot` client. The run returned to the original niri session and its nested client stayed connected.

The internal `PIXA3854:00 093A:1343 Touchpad` reported 24 units/mm from the device, Yambaru acceleration at speed `0.1` and native drag enabled. Two live reloads switched tapping off and back on. No physical pad motion or button presses occurred, so this checks the applied settings, not gesture behavior.

Two follow-up trials on the Framework returned to niri but reported a missing pad. The captured failure showed `eDP-1` before its first flip, with no pads listed yet. The runner now waits for a confirmed presentation and any required pad. The corrected check passed with the captured startup state and five samples from the successful run. A live rerun of the corrected build is still pending.

The `yambaru-native-smoke` NixOS guest exercised both pad policies on VKMS:

- With `--require-pad`, a missing pad failed at the startup deadline. Disconnecting the caller during the next trial also returned to the original desktop. The same armed login then passed with a pad attached after the first flip and again with the pad already present. Each run confirmed five increasing frame IDs, focused `foot` and switched tapping on/off/on on the 31 counts/mm pad.
- Without `--require-pad`, the display-only trial focused `foot`, confirmed three increasing frame IDs and reported the absent touchpad as skipped.

Both logins released the devices and restored the original Wayland desktop. After each `stop`, a fresh run was refused. An independent guest run used `python3 -I -B tests/host/runner.py` from a read-only checkout on a different spare VT. The same unprivileged login handled two successful runs without sudo. These checks cover automation, not physical gestures or link depth.

## S03

**Rendering and buffer lifetime** | Passed | Graphics, Display, Session, Test infrastructure

- [x] **S03.1** Match devices, validate SHM and DMA-BUF imports, compose linear RGBA16F with a cursor and submit on the session thread.
- [x] **S03.2** Honor acquire points and retire each lease only after all readers and scanout uses finish, including failure paths.
- [x] **S03.3** Schedule per-output deadlines, coalesce unsent work and separate flip feedback from pacing.
- [x] **Exit** `cargo xtask verify S03` and `nix flake check -L` passed. Lavapipe completed 1,000 submissions from 250 shared DMA-BUF commits with exactly 250 final releases. Input, timers and the other output progressed during a stall. See [S10.1](#s10) for the single-thread baseline.

The Wayland guest exercised implicit synchronization and a separate producer's explicit fence while the consumer buffer was already readable. Delayed acquisition, client destruction, failed submissions and supersession produced no early reads, duplicate releases or leaked leases. The guest kernel could not identify separate exports of the same DRM timeline. The production timeline manager stayed hidden; a private fixture tested timeline points.

On Linux 7.3.9, five client presentation receipts matched real flips on two 1280x720, 60 Hz VKMS outputs. One continued presenting while the other disconnected and returned with a new identity. This verifies virtual scanout and submitted pixels, not a physical display link.

## S04

**Gate A: HDR, effects and SDR capture** | Software checks passed. RX 6900 XT skipped for the Framework run. | Graphics, Display, Session, Test infrastructure

- [x] **S04.1** Latch color, intent, alpha and damage with each buffer. Blend premultiplied linear BT.2020 with 203-nit SDR white.
- [x] **S04.2** Exclude private content before blur, effects and caching. Validate WGSL and map each output and SDR capture separately.
- [ ] **S04.3** On the Radeon RX 6900 XT, confirm an actual PQ flip and measure the active link independently. Require RGB at 10 or more bits per component, BT.2020, ST 2084 and type 1 metadata. Force a failed transition and verify a fresh SDR frame with restored connector settings.
- [ ] **Exit** Pass the [S02 physical pad checks](#s02) on the Framework and the [mixed display procedure](../README.md#physical-hdr-and-mixed-displays-pending). Start with one PQ display, then add SDR output and SDR capture. Require editor white stable within one output code, distinct highlights below peak and clean fallback and recovery after reconnect.

`nix develop -c cargo xtask verify S04` and `nix flake check -L` passed. The independent CPU reference encoded 0, 100, 203, 400 and 1,000 nits as PQ10 codes 0, 520, 594, 668 and 769. Lavapipe preserved input codes 0 through 769 within one code. Before mapping, its half-opaque SDR white over black was within 0.1 nit of 101.5 nits.

With animation time and dithering fixed, changing protected pixels under blur left permitted captures byte-identical. Export left both display buffers unchanged. In the VKMS guest, `yambaru-patches` kept the editor at 244-245 in the 8-bit SDR PNG before, during and after the tagged PQ ramp. These are capture values, not panel measurements.

The complete atomic request passed simulated TEST_ONLY and commit checks. Injecting `ENOSPC` at either step required fresh SDR recovery. VKMS confirmed only SDR/XR24 flips, including after replug. Neither the framebuffer format nor `max bpc` proves link depth.

## S05

**Window membership and placement** | Needs gate A | Policy

- [ ] **S05.1** Combine homes and tags without duplicates. Preserve placements, empty tails and output affinity across hotplug.
- [ ] **S05.2** Assign one visible controller, fit previews and defer transfers during grabs.
- [ ] **S05.3** Solve scrolling and master-stack layouts with stable geometry, shared edges, floating and fullscreen states.
- [ ] **S05.4** Separate requested and committed geometry. Hit-test presented content through delayed commits and scrolling.
- [ ] **Exit** Compare against a set model and exercise mixed scales, delayed commits, round-trip transfers, tag removal and owner unplug.

## S06

**Navigation, input and animation** | Needs S05 | Session, Policy, Graphics

- [ ] **S06.1** Add cancellable four-finger navigation and overview, keeping three fingers for drag.
- [ ] **S06.2** Implement focus, modal grabs, drop targets, move and share actions, urgency and cancellation.
- [ ] **S06.3** Handle XKB, repeat, shortcut inhibition, paired releases, device settings and IME placement.
- [ ] **S06.4** Share paint and hit-test transforms. Bound animation, damage and effects with reduced-motion support.
- [ ] **Exit** Replay cancelled gestures, mixed-scale drops, modal and IME focus, reload and unplug. Check four-finger switching and three-finger isolation in the VM.

## S07

**Gate B: installable desktop** | Needs S05 and S06 | Services, Integration, Session

- [ ] **S07.1** Validate TOML and Nix settings, resolve includes and reload rules atomically with rollback.
- [ ] **S07.2** Package the session and CLI, status reporting, Waybar, portals, NixOS and Home Manager modules.
- [ ] **S07.3** Provide panels, decorations, selection, restricted data control, output controls, idle handling and SDR screenshots.
- [ ] **S07.4** Authorize privileged protocols and keep all outputs covered through hotplug and locker failure.
- [ ] **Exit** Exercise login, rollback, reload under grab, slow subscribers, lock and recovery, hotplug and resume. Run the native demo.

## S08

**Extended layouts and workflows** | Needs gate B, parallel with S09 | Policy, Session

- [ ] **S08.1** Add strips, tabs, grids, monocle, recursive splits and height presets with stable restoration.
- [ ] **S08.2** Add simulated fullscreen, minimize, sticky and always-on-top states and scratchpads with failed-launch recovery.
- [ ] **S08.3** Add jump labels, scoped switching, hot corners, shortcut help, accessibility, modes, touch and pickers.
- [ ] **Exit** Round-trip layouts under client churn. Exercise launch failures, rapid toggles, keyboard access and privacy changes during transitions.

## S09

**Compatibility and authorized sharing** | Needs gate B, parallel with S08 | Compatibility, Services

- [ ] **S09.1** Associate rootless X11 surfaces in either order and preserve menu stacking, focus, selection, drag and privacy policy.
- [ ] **S09.2** Bind SDR PipeWire streams to grants with bounded buffers, indicators, source switching and immediate revocation.
- [ ] **S09.3** Authorize virtual devices and shortcuts separately, restrict targets and release held inputs on loss of access.
- [ ] **Exit** Test XWayland association, mixed scales and restart, then share, switch and revoke a tagged window through OBS or a browser.

## S10

**Gate C: performance and gaming** | Profiling starts in S03. Final qualification needs S08 and S09. | Display, Graphics

- [ ] **S10.1** From S03, trace median and p99 input latency, CPU preparation, Vulkan recording and submission, GPU time and missed deadlines per output. Trial a render thread only if traces justify it.
- [ ] **S10.2** Qualify direct scanout against composition. Add opt-in VRR, temperature controls and escapable pointer confinement.
- [ ] **Exit** Attach timing distributions and the thread decision. Verify independent refresh, equivalent output, immediate fallback and safe retirement.

**S10.1 baseline from S03.** KVM, validated Lavapipe, one session thread, four warm-up rounds, then 100 synthetic pointer samples and 100 client commits per output. Each output submitted 100 measured frames. Values are p50/p99 in microseconds. Input timestamps have millisecond resolution. GPU durations use Vulkan timestamp queries.

| Output | Input | Prepare | Record | Submit | GPU | Missed |
|---|---:|---:|---:|---:|---:|---:|
| 640x480, 60 Hz, 100% | 516/1026 | 18/36 | 286/363 | 74/118 | 2483/4057 | 0/100 |
| 960x720, 60 Hz, 150% | 515/994 | 17/40 | 104/307 | 27/320 | 4791/6637 | 0/100 |

A miss means more than one refresh elapsed from the scheduled repaint to the test controller's flip confirmation. Before the fence retry fix, both outputs missed 200/200 submitted frames on the same input workload. The frame counts differ, so this is not a GPU speedup measurement. Keep rendering on the session thread. Mixed-refresh hardware, HDR capture, scrolling and slow-subscriber measurements remain open.

## S11

**Gate D: specialist features** | Needs gate C | Qualify each item independently

- [ ] **S11.1** Policy: restore focus, slots and layouts across deck mode, grouped outputs, tiled scratch space and terminal replacement.
- [ ] **S11.2** Session: verify magnification and tablet mappings across zoom, rotation, scaling and output removal.
- [ ] **S11.3** Graphics: validate ICC transforms, independent mirrors and private virtual displays per target.
- [ ] **S11.4** Display: exercise multi-GPU import or copy, asynchronous flips, DRM leases, revocation and session recovery.
- [ ] **Exit** Enable only tested device combinations, each with a verified fallback.

L01-L15 remain deferred. The two inventory rows marked X are excluded.
