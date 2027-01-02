# Yambaru TODO

**Active: [S10.1](#s10).** Improve browser pacing, fenced display submission, fractional workspace motion and per-output scheduling. Keep the Framework 120 Hz and [fullscreen](#s06) gates open.

## Delivery map

| Stage | Needs | Exit |
|---|---|---|
| [S00](#s00) | - | Pinned build, replay and VM boot |
| [S01](#s01) | S00 | Headless and nested Wayland with IPC |
| [S02](#s02) | S01 seat and clients | Native display and physical trackpad |
| [S03](#s03) | S00, S01 clients | Vulkan and safe buffer retirement |
| [S04](#s04) - A | S02, S03 | Physical input, mixed HDR and SDR capture |
| [S05](#s05) | Gate A | Workspaces, tags and layouts |
| [S06](#s06) | S05 | Navigation, input and animation |
| [S07](#s07) - B | S05, S06 | Installable desktop and recovery |
| [S08](#s08) | Gate B | Layouts and window workflows |
| [S09](#s09) | Gate B | XWayland and authorized sharing |
| [S10](#s10) - C | S08, S09 | Performance and gaming |
| [S11](#s11) - D | Gate C | Device-specific qualification |

Software checks do not close physical gates. See the [changelog](../CHANGELOG.md) for changes by item.

### Daily-driver priorities

1. Responsiveness and frame pacing (S10.1).
2. Scriptable actions, window rules and live monitor changes (S07.7-S07.9).
3. Defaults and optional onboarding (S07.5-S07.6).
4. Framework input, HDR, lock, docking and recovery (S02, S04, S07.10).
5. Transitions and effects (S06.4, S06.6).

## S00

- [x] **S00.1** Pin the Nix shell, stable compiler, nightly rustfmt, omp Rust server, workspace dependencies and project-local libinput patches.
- [x] **S00.2** Probe input, protocols, DMA-BUF, synchronization and display capabilities.
- [x] **S00.3** Provide deterministic replay, private clients, simulated outputs, CI and a VKMS guest.
- [x] **S00.4** Calibrate per-pad motion and test fractional movement, both gain transitions and history resets.
- [x] **Exit** Reproduce a seeded replay, compare equivalent motion at two resolutions and boot VKMS with a virtual touchpad.

## S01

- [x] **S01.1** Run headless and nested XDG sessions with SHM, seats, popups, callbacks and relative motion.
- [x] **S01.2** Authenticate local peers and bound IPC frames.
- [x] **S01.3** Order revisions, recover from gaps and settle admitted requests on shutdown.
- [x] **S01.4** Require Compio 0.20.0-beta.2 on `io_uring` for every session, `yam` and fixtures. Verify denial without fallback, timer progress and descriptor cleanup.
- [x] **Exit** Map, resize and close two clients on each backend. Verify input, timers and one event per accepted action under IPC load.

## S02

- [x] **S02.1** Present SDR via DRM and handle seat loss, zero outputs, resume and replug.
- [x] **S02.2** Route native three-finger drag through grabs, selection, moves and serial-checked file drops.
- [x] **S02.3** Preserve first-frame motion, tapping and recontact while reserving four fingers for navigation.
- [x] **S02.4** Apply one calibrated acceleration curve to pointing and dragging. Report calibration fallback.
- [ ] **Exit** On the Framework pad, verify fast drag motion in the press frame with tapping enabled. With tap on and off, test fine movement from rest, selection, tab, title-bar and Mod drags, and cross-app drops. Require balanced buttons and no unintended switches.

Framework Laptop 13 Pro: Linux 7.3.9, Intel `xe`, `eDP-1` at 2880x1920, 120 Hz, SDR/XR24. Desktop trials at 150% and 170% returned to niri. The pad reported 24 counts/mm. Physical gestures and link depth remain unverified.

## S03

- [x] **S03.1** Validate SHM and DMA-BUF imports, match devices and compose linear RGBA16F with a cursor.
- [x] **S03.2** Honor acquire fences and retire buffers after all readers and scanout uses, including failure paths.
- [ ] **S03.2** Fix the `yambaru-wire` check that misses a passing test when Vulkan diagnostics split its result line.
- [x] **S03.3** Schedule outputs independently and separate frame pacing from presentation.
- [x] **Exit** Verify 1,000 submissions with one final release per shared commit and continued input, timers and presentation during an output stall.

## S04

- [x] **S04.1** Latch color, intent and alpha with each buffer. Blend in linear BT.2020 with 203-nit default SDR white.
- [x] **S04.2** Filter protected content before effects and caching. Validate WGSL and map capture separately.
- [ ] **S04.3** On authorized hardware, confirm a composed PQ flip and independently measure RGB at 10+ bits per component, BT.2020, ST 2084 and type 1 metadata. Force failure and verify a fresh SDR frame and restored properties. Skip the RX 6900 XT.
- [ ] **Exit** Pass [physical pad checks](#s02). Add SDR output and capture to a PQ display. Require stable editor white within one output code, distinct highlights below peak, clean fallback and reconnect recovery.

## S05

- [x] **S05.1** Deduplicate homes and tags, retain empty tails and restore output affinity after hotplug.
- [x] **S05.2** Assign one visible controller, fit previews and defer transfers during grabs.
- [x] **S05.3** Restore scrolling and master-stack geometry after floating, maximize and fullscreen.
- [x] **S05.4** Hit-test displayed content through pending commits, scale changes and scrolling.
- [ ] **Exit** After gate A, repeat set-model and delayed-commit tests at 100% and 150%. Transfer control both ways, remove a tag and unplug the owner.

## S06

- [x] **S06.1** Support four-finger navigation, overview, cancellation and three-finger drag without conflicts.
- [x] **S06.2** Navigate, move, share and resize windows while respecting popup and modal grabs. Keep status in IPC, not over windows.
- [x] **S06.3** Handle keyboard layouts, repeat, inhibition, paired key releases, input settings and device switches. Exercise private IME focus.
- [x] **S06.4** Match painted and interactive shapes. Support styling, reduced motion, niri spring timing, fullscreen without squeezing and interrupted workspace changes.
- [x] **S06.4** Keep incoming and departing tiles aligned when scrolling in either direction, reversing a workspace switch or rejecting a frame.
- [x] **S06.4** Preserve the displayed edges while a half-width tile grows to fit, maximize or fullscreen. Verified early and late replies, changed aspect, rejection, interruption and input bounds in isolation. Guest DRM passed delayed acquire and reversal. Repeat on the Framework.
- [ ] **S06.4** Check motion, gesture landing and remapped navigation on the Framework.
- [ ] **S06.5** Support a trusted input method in a normal login. Test composition and candidates across scales, revocation on lock and recovery after provider exit.
- [ ] **S06.6** Bring blur and custom effects to the desktop. Preserve interruptible timing and reduced motion, reject invalid reloads and exclude private pixels from effects and exports.
- [x] **Exit** Software checks cover mixed scales, cancelled gestures, modal grabs, IME focus and held keys across reload and unplug. Physical input remains open in [S02](#s02).

## S07

- [x] **S07.1** Validate TOML and Nix settings, includes and rules. Reload atomically with rollback.
- [x] **S07.2** Package the login, CLI, Waybar, portals and Nix modules. Verify timed return to the original login.
- [x] **S07.3** Support panels, decorations, selections, restricted data control, display power, idle inhibition and SDR screenshots.
- [x] **S07.4** Authorize privileged protocols. Keep all displays covered and revoke input and capture on lock, hotplug and locker failure.
- [ ] **S07.5** Ship usable defaults and a matching editable example. Test a fresh login without configuration, launching, navigation, scaling, input, reduced motion and safe exit. Preserve overrides on upgrade.
- [ ] **S07.6** After S07.5, add an opt-in, resumable and replayable tour using actual bindings. Teach two-app window management, workspaces, displays, gestures, keyboard alternatives, configuration, reload, recovery and exit. Preview changes and preserve settings on cancellation or failure.
- [ ] **S07.7** Expose focus, column movement, workspace travel and fullscreen through `yam` and IPC. Separate control from observation, reject stale targets and distinguish acceptance from presentation. Respect lock, grabs and physical consent without synthesizing input.
- [ ] **S07.8** Match title and app ID patterns, including regex. Define precedence and initial versus dynamic rules. Test late titles, manual moves, remapping and rollback on invalid rules.
- [ ] **S07.9** Reconfigure fractional scale, mode, rotation and mirrors live. Validate the whole arrangement first. Keep input on confirmed geometry and recover on rejection, failed presentation or unplug.
- [ ] **S07.10** Test a real Framework login through suspend, resume, mixed-scale docking, locker failure, VT return and reconnect. Verify keyboard, pad, display coverage and recovery of the original login.
- [ ] **Exit** Verify clean login, rollback, reload under grab, slow subscribers, lock and recovery, hotplug and resume. Demonstrate trackpad control, mixed HDR and SDR, and effects together on hardware.

## S08

- [x] **S08.1** Preserve state across strips, tabs, grids, monocle, recursive splits and size presets.
- [x] **S08.2** Support simulated fullscreen, minimize, sticky and pinned windows, and scratchpads with failed-launch recovery.
- [x] **S08.3** Provide jump labels, switchers, hot corners, shortcuts, accessibility, modes, touch and pickers.
- [ ] **S08.4** Add floating snap groups and placement rules. Restore bounds on detach or retile. Support live workspace rearrangement, detachable columns and keyboard swaps.
- [ ] **S08.5** Validate external layout geometry, retain focus and input authority, and fall back to built-in layouts on failure.
- [x] **Exit** Software checks cover client churn, failed launches, scratchpad reversals, keyboard navigation, AT-SPI and privacy during transitions. Gate B remains open.

## S09

- [x] **S09.1** Associate X11 windows in either arrival order. Preserve stacking, focus, selection, drag and privacy.
- [x] **S09.2** Bound PipeWire streams to approved sources with indicators, switching and immediate revocation.
- [x] **S09.3** Authorize devices and shortcuts separately, restrict targets and release held inputs on revocation.
- [ ] **S09.4** Extend copy-only X11 file drops to other formats and negotiated moves. Test cancellation and mixed-DPI text and pointer scaling.
- [ ] **S09.5** Simplify portal setup. Test concurrent browser and OBS receivers with independent grants, revocation, lock and source loss.
- [x] **Exit** Software checks cover XWayland restart and mixed scales plus sharing, switching and revoking a tagged window in Firefox. Gate B remains open.

## S10

- [x] **S10.1** [Compare rendering and motion](references/Compositor-Motion.md) and automate terminal and browser actions on Yambaru, niri and Hyprland.
- [x] **S10.1** Show unchanged tiles on the first frame after focus, swaps and workspace return. Verified both directions with idle clients, late replies and a full configure queue.
- [x] **S10.1** Copy only unchanged pixels from the previous Vulkan frame on partial redraws. Verify SDR and HDR edges against full redraws.
- [x] **S10.1** Check both swipe directions with an idle client. Reuse matching geometry on release and wait on a concurrent resize.
- [x] **S10.1** Redraw the desktop in full at 99% damage or above. Keep control-only receipts and smaller patches.
- [x] **S10.1** Report scanout copy, packed readback and up to 31 confirmed flip intervals per output in `yam snapshot`. Cover idle, discontinuity, mirror and lock boundaries.
- [x] **S10.1** Keep display buffers pinned through pending, confirmed and discarded flips. Check SDR and PQ fences, rejected commits and dumb-buffer recovery in KMS tests.
- [x] **S10.1** Check direct Vulkan output against packed host output in a disposable DMA-BUF guest. XR24 and XR30 matched with calibration, magnification and retained history. This does not test a physical connector.
- [x] **S10.1** Use up to three shared display buffers per eligible output. Retry temporary backpressure and fall back to dumb buffers after rejection. Dual VKMS verified the fallback, direct scanout, mirrors, lock and hotplug.
- [x] **S10.1** Render one desktop frame ahead of a pending flip without publishing its state. Check feedback, hit regions, reversal, discard, disconnect and measured vblank sequence wrap.
- [x] **S10.1** Verify shared display buffers on the Framework. Xe reported `timing.gbm` on all 31 settled action receipts, with no packed readback or CPU display copy reported. The initial modeset used the copy path.
- [x] **S10.1** Preserve the rendered successor when motion changes only a stationary pointer's local coordinates. In the isolated test, all three renders survived remapping and an input-region commit still replaced the stale one.
- [x] **S10.1** Reuse static windows beside repainting and partially clipped surface trees. At 170% with an exclusive panel, wallpaper and FPS, Lavapipe kept the original image through index changes, drew mismatched crops live and recovered on aligned frames. Measure reuse with Waybar on the Framework.
- [x] **S10.1** Start the FPS sample at the first confirmed motion frame. Replaying 4,014 Framework flips reduced active readings in the 40s from 155 to 10 without changing any raw interval. This measures the counter, not a rendering speedup.
- [x] **S10.1** Bound intermediate image allocations during expansion. A 41-step Lavapipe replay on one 2880x1920 slot needed 2 images instead of 17, with no replacements on the warm pass. Verified fallback with a full allocation table and injected Vulkan memory pressure. Native latency remains unmeasured after the change.
- [ ] **S10.1** Sustain 120 Hz in both workspace directions. Locate the two-refresh intervals during return to Tern and distinguish the long tail from motion before changing pacing.
- [ ] **S10.1** Keep horizontal motion smooth with a full-width, continuously repainting browser. Compare small and large tiles and separate client cadence from display refresh in a TestUFO-style workload.
- [x] **S10.1** Pace independent browser content on the next matching flip. Verified a newly exposed scrolling child, changed input, parent moves, presentation feedback and rejected frames. A 170% test with 2882x1867 source buffers kept all five prepared scroll positions.
- [ ] **S10.1** Submit shared display buffers with an unsignaled Vulkan fence when KMS can wait on it. Test rejection, retry, teardown and the unfenced fallback.
- [ ] **S10.1** Snap both sides of a workspace slide to the same physical seam at fractional scale. Check live pixels, cached pixels and hit testing at 170% with panel insets.
- [ ] **S10.1** Redraw only affected outputs for surface damage and pointer motion. Test stationary peers, output crossings and superseding layout changes.
- [x] **S10.1** Sample motion at the predicted flip on fixed-refresh outputs. Independent 60 and 120 Hz clocks, early submission, missed slots, idle expiry and clock resets passed. Only confirmed flips change input or complete callbacks.
- [x] **S10.1** Preserve small damage patches across intervening frame requests. Guest comparisons against a full repaint covered skipped transforms, failed uploads and rejected frames.
- [ ] **S10.1** Reduce full-width shared-memory upload costs without racing pool resize, fault recovery or client release. A 2882x1867 upload copies 21.5 MB even for a small patch.
- [x] **S10.1** Detach verified same-device linear client buffers on a private Vulkan queue. Guest checks covered rewrite after release, denied submission, cancellation, copier loss, delayed fences and independent scanout reads.
- [ ] **S10.1** Verify which Tern and browser buffers qualify on physical Xe. The guest proves the GPU copy, not native exporter identification.
- [x] **S10.1** Reuse layout while a gesture only translates windows. Check reversal, clamping, cropping and updates during a swipe.
- [x] **S10.1** Reuse styled workspace pages while their sampling grid matches. Isolated Vulkan tests cover moving stripes at 170%, focus rings, rejected updates, live wallpaper, cursor, capture privacy and weak HDR light through translucent windows.
- [x] **S10.1** Repeat horizontal focus and swaps, workspace switches and fullscreen transitions with two Tern windows and Firefox on all three compositors. Keep Yambaru's confirmed flip window and latest stage costs separate from primary framebuffer observations.
- [ ] **S10.1** Compare scrolling within Tern and Firefox to moving the same static windows. Record GPU, readback and CPU copy costs for every confirmed frame during motion, not only the last one.
- [ ] **S10.1** Trace dispatch, configure, commit, GPU readiness and first confirmed flip. Separate distinct Tern images, small and full redraws and display completions. Measure physical pointer and typing latency.
- [ ] **S10.1** Collect per-output median and p99 input, preparation, recording, submission and GPU times plus missed deadlines during scrolling, SDR capture and slow subscriptions on mixed-refresh HDR and SDR hardware. Bound background rates. Try a render thread only if justified.
- [x] **S10.2** Verify scale-1 SDR direct scanout against composition in VKMS. Add opt-in VRR, temperature controls and escapable pointer constraints.
- [x] **S10.2** In dual VKMS, finish the re-enable refresh before offering the next fullscreen buffer. Confirm the pending direct flip and its composited replacement independently.
- [ ] **S10.2** Resolve the WLCS confinement mismatch: a 300-pixel surface reports 299 + 255/256 instead of 299 on right and bottom edges. Also reproduced on `aea9f1b8`.
- [ ] **S10.2** Extend direct scanout only with equivalent output. Test physical VRR, mixed refresh, real fullscreen games and immediate fallback for overlays and capture.
- [ ] **Exit** Report distributions and the threading decision. Prove independent refresh, equivalent pixels and safe buffer retirement on physical displays.

75 Hz Pixman guest, two Tern windows and Firefox 162: first primary framebuffer change after left focus, left swap or workspace return took 7.26 to 11.66 ms (5 samples, one round), previously 78.23 to 85.77 ms (15 samples, three rounds).

Lavapipe, 480x320 with two styled windows, after limiting the history copy to unchanged pixels: partial redraws used 7.5% less GPU time than full redraws at 80% coverage and 2.4% more at 99.1% (median of three paired runs, 32 samples per case). This does not measure hardware FPS.

### Framework comparison

2 January 2027, `dbd611c`, Framework Laptop 13 Pro (Intel Core Ultra Series 3), Linux 7.3.9, `xe`, eDP-1 at 2880x1920, 120 Hz and 170%. Yambaru Vulkan presented SDR/XR24; link depth unknown. Three rounds per compositor, 31 actions each, two Tern 1.0.1 windows and Firefox 162.0. Each compositor reproduced its baseline browser geometry, which differs slightly across desktops. The original niri login and mode were restored.

Dispatch to **first observed primary framebuffer change** (median ms). Before is the previous Framework run. Parentheses give usable repeats for Yambaru now. These are not confirmed flips, distinct images or input-to-photon latency.

| Action | Yambaru before | Yambaru now | niri 26.04 | Hyprland 0.57.2 |
|---|---:|---:|---:|---:|
| Focus left | 81.65 | 6.97 (5/6) | 13.63 | 14.98 |
| Focus right | 8.84 | 7.02 (6/6) | 14.43 | 15.37 |
| Swap left | 80.80 | 5.66 (1/3) | 15.01 | 15.88 |
| Swap right | 9.82 | unavailable (0/3) | 10.25 | 15.99 |
| Back to terminals | 80.73 | 6.62 (2/3) | 12.60 | 15.92 |
| Back to Firefox | 78.37 | 8.10 (3/3) | 11.13 | 13.30 |
| Enter fullscreen | 41.13 | 58.02 (3/3) | 22.64 | 16.26 |
| Restore | 77.72 | 33.93 (3/3) | 25.84 | 16.04 |

The observer excluded 491 of 1,591 Yambaru intervals around slow DRM reads in 29 actions. On return to Tern the median observed interval was 10.88 ms (33 of 88 usable), previously 15.73 ms. niri measured 8.74 ms and Hyprland 8.67 ms without observation gaps. Do not extrapolate a full-run FPS from the filtered subset.

Yambaru's **confirmed** trailing windows retain at most 31 intervals per action. Excluding the pre-action idle boundary, returning to Tern took one refresh 59 times, two refreshes 26 times and 158.33 ms once (86 intervals). Returning to Firefox took one refresh 90 times, two refreshes twice and three refreshes once (93 intervals). Median GPU work on the 31 settled frames was 1.77 ms, not a measure of peak motion cost.

Manual trace on `7b4a3b4`, same Framework at 170% with Waybar, wallpaper and FPS: 4,014 confirmed flips and 1,969 discarded renders. Of 1,685 consecutive active intervals ending in horizontal motion, 267 missed a refresh. Workspace slides missed 81 of 736. A discard occurred in 272 of those 348 late intervals. No workspace page was reused. First expansion peaked at 38.70 ms of renderer preparation.

On `de5be67` with the same hardware and shell, the 122 consecutive horizontal intervals after the first focus action all hit 120 Hz. Workspace slides missed 79 of 899 intervals (110 Hz). After widening the browser, horizontal motion missed 117 of 282 (74.4 Hz). All 116 frames rendered ahead hit their refresh. The browser fit kept its height. First expansion still peaked at 33.15 ms of preparation. This trial did not exercise true fullscreen.

Over 45 seconds without window motion, 2,959 full-width 2882x1867 shared-memory uploads (65.8/s) accompanied 4,077 confirmed flips (90.6/s). A discard occurred in 956 of the 1,168 late intervals. Every flip used shared display buffers. Neither clock measures browser callbacks or distinct images reaching the panel.

Only 5 of 925 workspace motion flips reused a page. Horizontal motion with the wide browser had no workspace page candidates. Of its 117 missed refreshes, 63 coincided with a discard. Across the other 54 the median Vulkan submission to display dispatch interval was 5.05 ms, followed by a median 1.75 ms inside KMS. These intervals can overlap with fenced submission; they are not a measured saving.

Isolated Firefox 162 with a local moving canvas, Lavapipe and a simulated 120 Hz flip clock: full-width animation callbacks rose from 80.0 to 117.9/s at 640x360 and from 73.5 to 85.1/s at 800x580 after the damage and pacing changes. At 800x580, 4 of 450 prepared frames were discarded instead of 191 of 229. These short software runs do not establish TestUFO or panel rates on Xe.

## S11

- [x] **S11.1** Restore focus, slots and layouts across deck, grouped displays, tiled scratch space and terminal replacement.
- [x] **S11.2** Check magnification and tablet mapping under zoom, rotation, scaling and unplug.
- [x] **S11.3** Isolate ICC profiles, mirrors and private virtual outputs per target.
- [x] **S11.4** Exercise GPU import and copy, asynchronous flip fallback, DRM leases, revocation and recovery in fixtures.
- [ ] **Exit** Qualify device combinations independently with verified fallback. Physical tablets, panel calibration, second-GPU reconnect, asynchronous flips, headset detection and multi-connector leasing remain unverified.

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

Row numbers start at one in each section of the [feature plan](references/Wayland-Feature-Plan.md).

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
