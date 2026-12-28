# Yambaru — Wayland compositor implementation handoff

## Summary

**Yambaru** is a Rust Wayland compositor for Linux. Start with precise trackpad control, mixed HDR and SDR, and custom effects. The first usable session combines [niri’s scrolling workspaces](https://niri-wm.github.io/niri/Workspaces.html) with [Mango’s layouts](https://mangowm.github.io/docs/wm/window-management/layouts/) and [tags](https://mangowm.github.io/docs/wm/window-management/rules/). Each window has one home, optional tags and a placement in each matching workspace.

| Layer | Stack |
|---|---|
| Session | `yambaru` · Rust, [Smithay](https://github.com/Smithay/smithay), Wayland, libseat, udev |
| Runtime | [Compio](https://docs.rs/compio/latest/compio/runtime/struct.Runtime.html) on one thread · io_uring with polling fallback · optional `compio-calloop` |
| Trackpad | Unaccelerated libinput motion · Yambaru’s analytic MacBook curve in Rust · native three-finger drag with a local Nix override · four-finger navigation |
| Graphics | Vulkan via ash · linear RGBA16F · WGSL via Naga · DMA-BUF · atomic DRM/KMS · HDR10 |
| Desktop | `yam` CLI · Unix socket IPC · TOML · Waybar · XWayland · PipeWire and portals |
| Build | `flake.nix` · default [numtide/devshell](https://github.com/numtide/devshell/blob/main/flake.nix) · NixOS and Home Manager |
| Tests | Rust replay · headless Wayland · NixOS QEMU/KVM · VKMS · uinput · Mesa Lavapipe |

**First demo.** Select text and drag a browser tab and a file with three fingers. Use four fingers to switch projects. Share a browser across two monitors through a tag, transfer control, unplug one display and restore both layouts on reconnect. Play HDR video beside an SDR editor. Apply a custom panel effect and capture an SDR image. The editor’s white level stays stable.

## Agent workflow

**Leader.** Coordinate and dispatch only. Keep a compact task list with dependencies, path owners, base and candidate commits, verdicts and blockers. Send each agent its task, relevant reference sections, allowed paths and exit check. Keep source, diffs, logs, testing, review and integration with the assigned agents.

**Implementor.** Own one branch and one [Git worktree](https://git-scm.com/docs/git-worktree) per assignment. Read the relevant code and tests, add a regression case, implement the change and return the candidate commit with check results. Ask the leader to route changes outside your paths to their owner.

**Reviewer.** Use a separate detached worktree at the exact candidate commit. Inspect the diff against the assigned base, verify path ownership, rerun the exit check and exercise a failure case. Report `approve` or `changes requested` with the commit and actionable findings. Send fixes back to the implementor and review the replacement commit.

**Integration implementor.** Land approved commits in dependency order in the integration worktree. Rerun affected checks on the combined tree. Send conflict resolutions and other changes through fresh review. Return the integrated commit and gate result to the leader.

**Task references.** This handoff sets the runtime and stage order. Use [Wayland-Feature-Plan.md](references/Wayland-Feature-Plan.md) for the 155 inventory rows, [Wayland-Compositor-RFC.md](references/Wayland-Compositor-RFC.md) for ownership and color math, and [Smithay-Feature-Survey.md](references/Smithay-Feature-Survey.md) for design precedents.

### Worktree setup

The leader keeps a read-only control checkout. Integration uses its own worktree. Assign one writer per path and a separate reviewer for each candidate. Agree on a fixture with the adjacent owner before changing a contract.

```sh
git worktree add -b "impl/$task" "../impl-$task" "$base"
git worktree add --detach "../review-$task" "$candidate"
```

**Dispatch example.** S00.4 · Session implementor + independent reviewer · `crates/yambaru-wayland/` · base SHA from S00.3 · replay slow motion and verify both curve transitions against the reference.

## Delivery map

Dispatch S00 to the integration implementor first. Once its contracts compile, run S01.1, S01.2 and S03.1 in parallel. Run S08 and S09 concurrently after gate B.

| Stage | Depends on | Exit target |
|---|---|---|
| S00 | New or existing checkout | Default devshell, Rust trackpad acceleration, replay and VM boot |
| S01 | S00 | Two headless clients, relative motion, nested session and Compio IPC |
| S02 | S01 seat and test client | Native SDR, calibrated libinput motion and VM drag |
| S03 | S00 contracts, S01 client for integration | Vulkan composition and safe buffer retirement |
| S04 · A | S02 + S03 | Verified mixed HDR, SDR capture and effects |
| S05 | Gate A | Dynamic workspaces, tags and two layouts |
| S06 | S05 | Navigation, overview, input and animation |
| S07 · B | S05 + S06 | Installable desktop with lock, rules and Waybar |
| S08 | Gate B | Extended layouts, window tools and accessibility |
| S09 | Gate B | XWayland, portal sharing and remote input policy |
| S10 · C | S08 + S09 | Tested gaming and presentation optimizations |
| S11 · D | Gate C | Individually qualified specialist features |

## Architecture and ownership

| Implementor | Exclusive paths | Responsibility |
|---|---|---|
| Integration | `flake.nix`, lockfiles, root manifests, CI, `nix/`, `xtask/`, `crates/yambaru/`, `README.md` | Dependencies, wiring, packaging, integration |
| Policy | `crates/yambaru-core/` | State, focus, rules and layouts |
| Session | `crates/yambaru-wayland/`, `crates/compio-calloop/` | Protocols, seats, trackpad acceleration and gestures, compatibility |
| Display | `crates/yambaru-kms/` | Device session, outputs, commits and flips |
| Graphics | `crates/yambaru-render/`, `crates/yambaru-color/` | Vulkan, HDR, effects and capture |
| Services | `crates/yambaru-ipc/`, `crates/yambaru-io/`, `crates/yam/` | IPC, CLI, configuration and portals |
| Compatibility | `crates/yambaru-xwayland/` | XWM and X11 integration |
| Test infrastructure | `tests/` | Wayland clients, trace replay, NixOS VM and hardware fixtures |

```mermaid
flowchart TD
    WL["Wayland display and listener"] --> EVT
    SRC["Smithay event sources"] -->|Direct readiness| EVT
    SRC -.->|If required| SHIM["compio-calloop"]
    SHIM -.-> EVT
    subgraph SESSION["Single session thread"]
        EVT["Compio main loop"] <--> IO["Local IPC and file tasks"]
        EVT --> CORE["Policy and layout"]
        CORE -->|Immutable frame plan| RENDER["Record and submit Vulkan commands"]
    end
    RENDER --> GPU["GPU execution"]
    GPU -->|Fence readiness| EVT
    EVT -->|Atomic commit| KMS["DRM and KMS"]
    KMS -->|Flip or failure| EVT
    GPU --> CAP["Permitted capture"]
```

**Main loop.** One Compio thread owns Smithay, policy, Vulkan recording and submission, and KMS commits. Publish a revision after each validated action batch. Release state borrows before awaiting. Use local tasks for sockets and files. Observe GPU completion asynchronously. S10.1 defines the evidence required for a render thread.

**Contracts.** Use a session epoch and generation-checked IDs. Keep policy types independent of Smithay and Vulkan.

| Contract | Minimum fields | Consumer rule |
|---|---|---|
| Action request | Request ID, principal, target, expected revision, action | Validate authority and current identity before mutation. Derive the principal at ingress. |
| Policy result | Revision, changes, focus intent, configure requests, effects | Publish once. Dispatch side effects only after success. |
| Surface commit | Surface ID, commit ID, buffer lease, crop, damage, color, acquire and release points | Latch as one unit. A late buffer cannot change the current owner. |
| Frame plan | Output generation, frame ID, deadline, scene revision, permitted draws, target transform | Discard obsolete unsent work and release its leases. |
| Frame ready | Output generation, frame ID, framebuffer handle, render fence, used leases | Reject stale output generations. Complete GPU accounting even on rejection. |
| Service result | Request ID, relevant generations, outcome or cancellation | Apply only to the intended live target. Resolve every admitted request once. |

**Frame budget.** Cache shader pipelines. For isolated blocking work such as image encoding, bound [spawn_blocking](https://docs.rs/compio/latest/compio/runtime/fn.spawn_blocking.html) calls and pass owned data.

**Fairness.** Start with 64 inbox slots, 32 active jobs and 16 messages per turn. Return `Busy` at capacity. Reserve replies, coalesce replaceable telemetry and check input and frame deadlines between batches.

**Shutdown.** Wake the session independently of the inbox. Stop admission, settle requests, unregister sources, cancel waits and retire GPU and scanout uses before releasing resources.

### Compatibility shims

Use direct Compio readiness first. For a proven gap, reuse a maintained adapter or isolate it in `compio-<dependency>`. Keep each source under one dispatcher. Remove the shim when the direct path passes its tests.

For `compio-calloop`, watch a persistent duplicate of the [poller FD](https://docs.rs/calloop/latest/calloop/struct.EventLoop.html). Run `dispatch(Duration::ZERO, state)` initially and on readiness, deadlines or deferred work. Bound each batch.

Schedule explicit wakes for [calloop timers](https://docs.rs/calloop/latest/src/calloop/sys.rs.html), [queued libinput events](https://smithay.github.io/smithay/src/smithay/backend/libinput/mod.rs.html) and idles. Recompute the earliest wake on every scheduling change. Adapt the source or expose a narrow prepare-and-dispatch hook when needed.

## Gate A · Prove the input and graphics stack

### S00 · Create the build and contracts

**Implementors** Integration, Session and Test infrastructure. **Read** RFC §§1 and 4, [Anvil’s backend guide](https://github.com/Smithay/smithay/blob/master/anvil/README.md) and the [Compio workspace](https://github.com/compio-rs/compio).

**S00.1 — Default development shell.** Pin nixpkgs and `github:numtide/devshell` in `flake.nix`. Apply `devshell.overlays.default` and use `pkgs.devshell.mkShell` for [`devShells.<system>.default`](https://nix.dev/manual/nix/latest/command-ref/new-cli/nix3-develop.html). Commit `flake.lock` and `Cargo.lock`. Use the same dependency definitions for the shell, packages and CI.

**Temporary libinput override.** Integration copies only the [three-finger drag hunk](https://github.com/George-Miao/nix-config/blob/main/unit/sys/niri/macbook-touchpad.patch#L1-L15) for `src/evdev-mt-touchpad-gestures.c` into `nix/patches/libinput-3fg-drag.patch`. Append it to existing patches with `pkgs.libinput.overrideAttrs`. Scope the result to Yambaru’s package, default devshell and tests. Verify the packaged compositor loads that build. Keep acceleration in Rust under S00.4. Retire the override when upstream passes the S02 fast-start regression.

**S00.2 — Dependencies and probes.** Supply Rust, Cargo, rustfmt, Clippy, the C toolchain, pkg-config, Wayland tools, libinput, XKB, udev, libseat, GBM, libdrm, Vulkan loader, validation layers, Mesa Lavapipe, XWayland, PipeWire, foot, libinput tools, WLCS, QEMU and guest test dependencies through the flake. Probe native drag, unaccelerated motion, axis resolution, color protocols, DMA-BUF import, fences and KMS properties. Emit capabilities and shim requirements as test output.

**S00.3 — Test harness.** Integration wires the workspace, CI, `cargo xtask verify <stage>` and `cargo xtask replay <trace>`. Test infrastructure owns XDG clients, a manual clock, seeded event replay, fake connectors, delayed GPU completions and the bootable VM below. Record the submitting thread ID.

**S00.4 — Trackpad acceleration.** Session owns a pure Rust filter per pad. Use [the analytic MacBook gain](https://github.com/George-Miao/nix-config/blob/main/unit/sys/niri/macbook-touchpad.patch#L25-L55) from the first motion test. Estimate physical speed from unaccelerated deltas and event timestamps in µs. Apply the [speed factor and DPI normalization](https://github.com/mix-mirror/libinput/blob/1.32.0/src/filter-touchpad.c#L93-L137) once, with speed setting `0.1` by default. Preserve fractional `f64` motion with zero dead zone. Use the finite rest gain on the first event, after idle and on non-increasing timestamps. Reset history on resume, recalibration or removal.

**Exit.** From a clean worktree, `nix develop -c cargo xtask verify S00` replays identical traces twice. Check gain near zero, at both joins and in the square-root tail against reference values. Repeat equivalent physical motion at two device resolutions. `nix flake check` boots the VM and confirms VKMS plus a recognized virtual touchpad.

### S01 · Run a Wayland client and IPC on Compio

**Implementors** Session, Services and Test infrastructure. **Needs** S00. **Read** [Wayland core](https://wayland.app/protocols/wayland), [XDG shell](https://wayland.app/protocols/xdg-shell), [UnixListener](https://docs.rs/compio/latest/compio/net/struct.UnixListener.html) and [Compio filesystem operations](https://docs.rs/compio/latest/compio/fs/index.html).

**S01.1 — Nested session.** Use [PollFd](https://docs.rs/compio-runtime/latest/compio_runtime/fd/struct.PollFd.html) for the [listener](https://docs.rs/wayland-server/latest/wayland_server/struct.ListeningSocket.html) and [display](https://docs.rs/wayland-server/latest/wayland_server/struct.Display.html). Accept, dispatch and flush on each relevant turn. Support XDG configure, SHM, seats, cursor, popups, subsurfaces and callbacks on nested SDR and headless targets. Feed synthetic pad events through S00.4. Use nested host cursor positions directly. For [relative pointers](https://wayland.app/protocols/relative-pointer-unstable-v1), send the computed delta alongside the original unaccelerated vector and timestamp, including during pointer lock.

**S01.2 — IPC.** Implement `yam version`, `yam snapshot`, `yam subscribe` and a test action. Use a private Unix socket, peer credentials, versioned length-prefixed JSON, a 1 MiB frame cap and bounded subscriber queues.

**S01.3 — Ordering.** Send a snapshot at revision R and subsequent deltas in order. Resync on gaps. Use one reducer for IPC and bindings. Exercise failed tasks, one-slot queues and shutdown.

**S01.4 — Optional shim.** Test io_uring and polling with quiet timers, queued input, nested idles, earlier deadlines, removal, heavy IPC and shutdown. Confirm timely wakes, idle sleep and descriptor cleanup.

**Exit.** Two headless clients map, resize and close. Repeat with `foot` nested. Each accepted `yam` action yields one revision and one matching subscription event. Seat input and timers progress under load. Every admitted request settles on shutdown.

### S02 · Native display and trackpad

**Implementors** Display, Session and Test infrastructure. **Needs** S01 seat and client. **Read** RFC §3, [libinput three-finger drag](https://wayland.freedesktop.org/libinput/doc/latest/drag-3fg.html), [Rust device configuration](https://docs.rs/input/latest/input/struct.Device.html) and [fast swipe behavior](https://www.mail-archive.com/wayland-devel@lists.freedesktop.org/msg44047.html).

**S02.1 — Native session.** Acquire a seat, enumerate devices and select a primary plane and known SDR mode. Start with CPU copies into DRM dumb buffers for VKMS and native SDR. Match connectors and EDIDs. Test suspend, unplug, zero outputs, resume and replug. Verify source ownership for libseat, udev, libinput and DRM.

**S02.2 — Native three-finger drag.** Enable it per capable pad on add, resume and reload. Feed libinput’s button and motion events into normal pointer grabs, XDG moves and data-device drags. Validate the initiating serial and transfer a test URI between clients. Keep tap, tap-drag and drag lock independent. Defer changes during grabs.

**S02.3 — Gestures.** With tap-to-click and three-finger drag enabled on an internal pad, start dragging at the first drag-or-swipe decision. Libinput emits the left press and pending motion in that frame, even for fast starts. Preserve upstream behavior for other configurations, lift and recontact. Reserve four fingers for navigation. Consume residual three-finger swipes and balance button state on cancellation, lock or unplug.

**S02.4 — Native motion.** Feed [Smithay’s libinput deltas](https://smithay.github.io/smithay/src/smithay/backend/libinput/mod.rs.html#264-290) from `delta_unaccel()` into S00.4 before clipping or coalescing. Both axes use the [pad’s X resolution](https://github.com/mix-mirror/libinput/blob/1.32.0/src/libinput.h#L1364-L1386). Read it on device add, allow a per-pad override and report a libinput fallback if calibration is unavailable. Use the same curve for pointing and three-finger dragging. Keep scroll, swipe, pinch and mouse events on their own paths.

**Exit.** Pass the VM drag suite. On a physical internal pad check fine pointing and dragging from rest, fast starts with first-frame motion when tapping is enabled, selection, tab and title-bar moves, Mod-drag and cross-app file drops with tap on and off. Require continuous motion, balanced buttons and zero workspace switches.

### S03 · Render and retire buffers correctly

**Implementors** Graphics with Display. **Needs** S00 to start offscreen, S01 for clients and S02 for the native flip. **Read** [ash](https://docs.rs/ash/latest/ash/), [Vulkan threading](https://docs.vulkan.org/guide/latest/threading.html), [Linux DMA-BUF](https://wayland.app/protocols/linux-dmabuf-v1), [DRM syncobj](https://wayland.app/protocols/linux-drm-syncobj-v1) and [presentation feedback](https://wayland.app/protocols/presentation-time).

**S03.1 — Compose.** Match DRM and Vulkan devices. Intersect formats and modifiers, validate plane offsets, strides and FD ownership. Import SHM and DMA-BUF. Record and submit on the session thread. Render in linear RGBA16F with a software cursor. Return the frame and fence.

**S03.2 — Retire.** Track leases by commit and consumer. Honor explicit acquire points or implicit synchronization. Release after the final GPU read and any active scanout. Drain superseded frames and failed submissions exactly once.

**S03.3 — Present.** Compio schedules per-output deadlines. Coalesce unsent frames. Defer busy outputs until a fence wake. Pass ready frames or fences to KMS. Retire previous scanout on flip and report presentation or discard separately from pacing.

**Exit.** Delay acquire, reuse across outputs and capture, destroy a client and fail a commit. Run 1,000 offscreen frames with Mesa Lavapipe and fake flips. Require zero early reads, duplicate releases or leaked leases. Stall one display and verify input, timers and the other display progress. Trace the single-thread baseline.

### S04 · Prove native HDR with custom effects and SDR capture

**Implementors** Graphics and Display. **Needs** S02 and S03. **Read** RFC §5, [Wayland color management](https://wayland.app/protocols/color-management-v1), [color representation](https://wayland.app/protocols/color-representation-v1), [BT.2100](https://www.itu.int/rec/R-REC-BT.2100/en), [DRM/KMS](https://docs.kernel.org/gpu/drm-kms.html) and [atomic userspace API](https://docs.kernel.org/gpu/drm-uapi.html).

**S04.1 — Color.** Latch color, intent, alpha and damage with each buffer. Decode untagged sRGB and tagged PQ to linear BT.2020 D65. Handle encoded premultiplication before decoding and blend premultiplied linear RGB. Set one unit to 100 cd/m² and SDR white to 203 cd/m². Preserve highlights until target mapping.

**S04.2 — Effects.** Filter private surfaces and transients per destination before blur, sampling and caching. Verify a translucent panel and a local WGSL effect through [Naga](https://docs.rs/naga/latest/naga/). Tone-map, gamut-map, encode and dither once per target. Export SDR separately.

**S04.3 — Signal.** Prove the composed primary plane first. Test and commit the complete mode, planes, colorspace, PQ metadata and 10-bit path. Check actual link depth independently. After failure restore a working SDR frame, metadata and connector properties.

**Exit · Gate A.** Pass the S02 VM and physical trackpad checks. Run color and privacy fixtures offscreen against an independent CPU reference, then verify the real display path.

- **Math.** Before mapping or dithering, full-range PQ10 neutral inputs of 0, 100, 203, 400 and 1,000 cd/m² should encode to 0, 520, 594, 668 and 769 within one code. A half-opaque 203-nit patch over black yields 101.5 cd/m² before output mapping.

- **Privacy.** Change every pixel under a protected surface while the blur and animation run. With deterministic timing and dithering, the permitted capture stays identical. Confirm that enabling capture leaves the physical target’s render values unchanged.

- **Hardware.** Exercise one PQ display first, then a simultaneous SDR output and SDR capture. Compare an SDR editor patch before and after opening a tagged HDR client. Require stable SDR values within one output code under a fixed transform, visible highlight separation below the chosen peak and clean fallback after forced failure and reconnect.

## Gate B · Deliver the first usable desktop

### S05 · Give windows a home and project placements

**Implementor** Policy. **Needs** Gate A for integration. **Read** RFC §2, inventory §§1–3, [fractional scaling](https://wayland.app/protocols/fractional-scale-v1) and [viewporter](https://wayland.app/protocols/viewporter).

**S05.1 — Membership.** Union home windows with matching tags. Deduplicate by window ID and store placements by window/workspace pair. Apply hiding and minimization next. Keep move, share, hide and close separate.

- Maintain one empty tail per output. New home windows consume it. Names and saved subscriptions retain workspaces.

- Restore order and output affinity on replug, honoring manual moves. Preserve state across sleep and periods with zero displays.

**S05.2 — Control.** Keep the visible owner, then prefer visible home, recency and stable ID. Only the owner sets size, scale and color feedback. Fit previews to their slots. Consume both halves of the transfer click. Defer transfers during grabs. Report actual output membership.

**S05.3 — Layout.** Solve scrolling columns and master–stack from work area, constraints and prior state. Return geometry, clips, neighbors and drop targets. Restore widths, groups and scroll anchors per layout. Support floats, maximize and fullscreen. Round shared edges once.

**S05.4 — Configure.** Track requested size, serial and committed geometry separately. Hit-test the presented transform. Fit the last buffer through delayed commits and bound layout waits. Scrolling updates transforms. Popups follow the parent.

**Exit.** Compare generated actions with a set model. In the headless suite, delay a client commit across 100% and 150% scales. Transfer A→B→A, remove a tag and unplug the owner. Verify unique placements, at most one controller and stable geometry.

### S06 · Make navigation, input and animation coherent

**Implementors** Session and Policy, with Graphics for animation. **Needs** S05. **Read** RFC §§2–3, [XDG activation](https://wayland.app/protocols/xdg-activation-v1), [text input](https://wayland.app/protocols/text-input-unstable-v3) and [input method](https://wayland.app/protocols/input-method-unstable-v2).

**S06.1 — Gestures.** Four fingers pan horizontally or switch workspaces vertically. Lock the axis after initial movement, track directly and settle on release. Roll back on cancellation. Four-finger pinch or Mod+O opens overview. Two fingers navigate there. Reserve three fingers for drag.

**S06.2 — Focus.** Show workspaces, tags and control indicators. Support Mod-drag move, resize and pan, insertion guides, edge autoscroll and Escape. A drop moves home. Share adds a tag. Handle urgency, directional focus, modal chains and grab ownership.

**S06.3 — Devices.** Implement XKB, layout memory, repeat, cooldown, shortcut inhibition and paired releases across reload. Support touchpad suppression while typing, natural scroll, handedness and lid or tablet changes. Keep IME popups with the active placement.

**S06.4 — Scene.** Share transforms across paint and hit testing. Draw rounded clips, focus rings, linear shadows and opacity. Expand damage for blur. Support springs, reduced motion and bounded WGSL hooks. Retain the last good pipeline.

**Exit.** Replay cancelled gestures, mixed-scale drops, modal grabs, IME focus, held keys across reload and unplug. In the VM, verify a four-finger swipe changes workspace once and three-finger drag leaves it unchanged.

### S07 · Install a safe login session

**Implementors** Services and Integration, with Session for privileged protocols. **Needs** S05 and S06. **Read** RFC §6, [layer shell](https://wayland.app/protocols/wlr-layer-shell-unstable-v1), [session lock](https://wayland.app/protocols/ext-session-lock-v1), [workspace](https://wayland.app/protocols/ext-workspace-v1) and [toplevel list](https://wayland.app/protocols/ext-foreign-toplevel-list-v1).

**S07.1 — Configuration.** Validate versioned TOML and matching Nix options, including per-pad drag, acceleration speed and resolution overrides. Resolve includes, reject cycles and apply atomically. Restore the last good revision on failure. Apply initial placement once, then reconcile dynamic privacy and appearance rules.

**S07.2 — Controls.** Package `yambaru` and `yam` together. Report the active acceleration source, speed, pad resolution, gestures, outputs, color, tags, focus, placements and fallback reasons. Supply Waybar JSON, shell clients, portal configuration, session entry, NixOS and Home Manager modules.

**S07.3 — Desktop.** Add decorations, panels, selection, restricted data control, output power, mode rollback, rotation and idle inhibition. Revalidate on resume. Export SDR screenshots by region, window or output.

**S07.4 — Lock.** Authorize privileged protocols through trusted session context. Revoke input and capture, invalidate cached previews and cover every display before confirming lock. Keep the cover through hotplug and locker failure.

**Exit · Gate B.** Exercise a clean login, invalid configuration, reload during a grab, a slow subscriber, lock during a popup, locker restart and unlock in the VM. Test hotplug and resume with simulated outputs and hardware. Verify rollback and complete lock coverage. Run the opening demo on a native setup.

## Gate C · Expand daily use and compatibility

### S08 · Extend layouts and window workflows

**Implementors** Policy with Session. **Needs** Gate B. **Read** Inventory §§1–8 and the S05 layout and S06 interaction fixtures.

**S08.1 — Layouts.** Add vertical strips, tabs, grids, monocle, recursive splits and height presets. Restore surviving members in layout order and insert newcomers once.

**S08.2 — Window states.** Add simulated fullscreen, minimize, sticky placements, always-on-top and scratchpads. Deduplicate launches and reclaim empty workspaces on launch failure.

**S08.3 — Navigation.** Add jump labels, scoped switching, optional hot corners, shortcut help, screen-reader feedback, modes, touchscreens and pickers. Respect privacy across blur and transitions.

**Exit.** Round-trip each layout while clients change. Test failed launches, rapid scratchpad toggles, keyboard navigation, accessibility and privacy changes mid-transition.

### S09 · Connect X11 applications and authorized sharing

**Implementors** Compatibility and Services. **Needs** Gate B. Can run alongside S08. **Read** [XWayland shell](https://wayland.app/protocols/xwayland-shell-v1), [ScreenCast backend](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.impl.portal.ScreenCast.html), [PipeWire streams](https://docs.pipewire.org/page_streams.html) and [image copy capture](https://wayland.app/protocols/ext-image-copy-capture-v1).

**S09.1 — XWayland.** Associate rootless X11 and Wayland surfaces by serial in either order. Reuse focus, selection, privacy and drag policy. Preserve menu stacking and test mixed scales and restart. Route calloop dependencies through S01.4.

**S09.2 — Sharing.** Bind grants to source and lifetime. Provide bounded SDR PipeWire streams for windows and outputs, visible indicators, authorized source switching, redacted metadata and immediate blanking on loss or revocation.

**S09.3 — Remote control.** Authorize virtual devices and background shortcuts independently of screen sharing. Validate every request against the current grant, restrict its target and balance held inputs on revocation, lock or disconnect. Expose only the protocol versions covered by tests.

**Exit.** Exercise both association orders, menus and XWayland restart. Share a tagged window through OBS or a browser, switch outputs and revoke access. Verify blanking, bounded buffers and released inputs.

### S10 · Qualify performance and gaming paths

**Implementors** Display and Graphics. **Needs** S08 and S09 for final qualification. **Read** RFC §§4–5 and the S03 retirement and S04 color fixtures.

**S10.1 — Profile.** From S03, measure median and p99 input latency, CPU frame preparation, Vulkan recording and submission, GPU time and missed deadlines per output. Repeat mixed-refresh HDR with SDR capture, scrolling and a slow subscriber. Bound background frame rates.

**Render thread decision.** Keep the inline renderer unless repeated traces attribute input delay or missed presentations to CPU rendering or driver stalls. Fix blocking waits first. Compare the same workload on the same hardware.

**Conditional trial.** Give one render thread bounded immutable plans and return tagged frames with fences. Keep policy, input and KMS on Compio. Retain the split only for repeatable latency or pacing gains that preserve buffer safety, color and privacy.

**S10.2 — Optimizations.** Require equivalent geometry, color, synchronization, cursor and privacy before direct scanout. Recompose atomically for capture, overlays, previews and effects. Add opt-in VRR, temperature controls and escapable pointer confinement.

**Exit · Gate C.** Compare with fully composited output. Verify independent refresh, immediate fallback, correct overlays and safe buffer retirement. Attach timing distributions and the rendering decision to the review.

## Gate D · Qualify specialist features independently

### S11 · Extend only the supported paths

**Needs** Gate C. **Read** Inventory D rows, [DRM leasing](https://wayland.app/protocols/drm-lease-v1) and the S10 reference measurements. Validate each capability independently.

| Assignment | Implementation | Exit evidence |
|---|---|---|
| S11.1 · Policy | Deck layout, synchronized output groups, temporary tiled scratch workspace and explicit terminal-to-child replacement | Restore layouts, prior focus and the original terminal slot after child exit, a failed launch and hotplug. Ungrouped outputs remain independent. |
| S11.2 · Session | Magnification and tablet mapping to a fixed output, active output or placement | Verify coordinate round trips under zoom, rotation, scaling and output removal. |
| S11.3 · Graphics | Per-display ICC calibration, independent mirror targets and virtual displays with explicit refresh and permissions | Compare calibrated patches, isolate each target’s transform and prove that mirrored capture obeys its own privacy policy. |
| S11.4 · Display | Multi-GPU import or synchronized copy, optional asynchronous flips and leasing eligible non-desktop connectors | Exercise incompatible modifiers, copy fallback, lease revocation and full desktop recovery after session loss. |

**Exit · Gate D.** Enable each qualified feature for the device combinations that passed. Include a tested fallback for unavailable capabilities.

## Scope after the planned stages

Keep L01–L15 deferred until the project owner selects one.

| Area | Later goals |
|---|---|
| Rearrangement | L01 live layout previews, L02 keyboard swaps, L03 bookmark jumps while moving, L04 detachable columns, L05 temporary fullscreen workspaces |
| Persistence and viewing | L06 parked applications, L10 live miniature views, L13 floating snap groups, L15 remote application reconnection |
| Graphics and diagnostics | L07 per-app color grading, L08 hardware overlay planes, L11 relative app scaling, L12 frame inspector |
| Extensibility and shell | L09 external Rust layout engines, L14 notification deferral while typing |

**Scope.** Use the overview and switcher for navigation, and the flake for packaging. The inventory marks the extra carousel and distribution-specific package as X.

## Test pipeline

### Checks for every change

Integration wires `xtask verify` to run formatting, Clippy, locked workspace tests and stage checks. Require seeded replay from S00, headless clients from S01 and the VM drag suite from S02. Run the VM on a Linux KVM builder. Expand seeds nightly.

```sh
nix develop -c cargo xtask verify S02
nix build -L .#checks.x86_64-linux.yambaru-headless
nix build -L .#checks.x86_64-linux.yambaru-vm
nix flake check -L
```

| Check | Fixture | Pass condition |
|---|---|---|
| Rust replay | Manual clock, fixed seed and ordered actions. Replay timestamped unaccelerated pad deltas. | Identical state and effects on replay. Check focus, ownership and placements against an independent model. Test both sides of timing boundaries. |
| Headless Wayland | Manual clock, private runtime directory, two [Wayland clients](https://docs.rs/wayland-client/latest/wayland_client/) with XDG and SHM, test-only input channel and virtual outputs at 100% and 150%. | Delay a configure acknowledgement, destroy a surface and unplug an output. Check both relative deltas, pointer lock, focus, geometry and buffer release. Run supported [WLCS](https://github.com/canonical/wlcs) cases. |
| Offscreen Vulkan | Lavapipe, fixed clock, fixed dither seed and synthetic patches. | Compare color against the S04 reference within tolerance. Check privacy and buffer lifetime. |
| NixOS VM | Real seat, kernel input, udev, libinput, Wayland and DRM. | Prove input delivery, selection, cross-client drag and a completed page flip. Match observable outcomes and causal order across runs. |
| Native qualification | Framework touchpad and Radeon RX 6900 XT with HDR and SDR displays. | Verify S02 feel, S04 link depth and HDR signaling, and S10 latency on the actual devices. |

### VM fixture and first regression

1. **Boot.** Define `tests/vm/default.nix` with [`pkgs.testers.runNixOSTest`](https://nix.dev/tutorials/nixos/integration-testing-using-virtual-machines.html). Pin the guest through `flake.lock`. Load [VKMS](https://docs.kernel.org/gpu/vkms.html) with `boot.kernelModules = [ "vkms" ];` and set `hardware.uinput.enable = true;`. From S02, run Yambaru as the active unprivileged tty user. Select DRM by driver name and fix the SDR mode, scale and locale.

2. **Create devices.** Give a guest helper access to [uinput](https://docs.kernel.org/input/uinput.html). Create a keyboard, mouse and [Type B touchpad](https://docs.kernel.org/input/multi-touch-protocol.html) with four or more slots, realistic axis ranges, resolutions, `BTN_TOUCH` and finger-count keys. Base the descriptor on a sanitized [libinput recording](https://wayland.freedesktop.org/libinput/doc/latest/tools.html). Assert [udev classification](https://wayland.freedesktop.org/libinput/doc/latest/device-configuration-via-udev.html) as `ID_INPUT_TOUCHPAD=1`. Set [`ID_INTEGRATION=internal`](https://github.com/mix-mirror/libinput/blob/1.32.0/src/evdev-mt-touchpad.c#L2751-L2766) on the guest test pad before libinput opens it.

3. **Synchronize.** Wait for `yam snapshot` to report native drag, Yambaru acceleration, the expected speed and pad resolution. Map clients A and B at fixed positions and wait for a flip. Verify mouse focus and key delivery to A, then reset the seat before the touchpad cases. Pace input inside the guest. Advance assertions on client events, `yam` revisions or presented frame IDs with a timeout.

4. **Drive the pad.** Emit slot, tracking ID and X/Y changes, ending each frame with `SYN_REPORT`. Lift with tracking ID `-1`. Verify fine pointing, text selection and one application of gain per motion event in both pointing and drag traces. With tapping enabled, replay a fast start that stock libinput classifies as a swipe. Require a left press and the first nonzero motion from the same input frame, with zero swipe events. Drag a known file URI from A to B with three fingers, continue with two, then lift. Assert one logical press and release, one matching payload at B, unchanged workspace and an idle seat.

5. **Exercise failure paths.** Check the same fast trace with tapping disabled and on an external pad against stock behavior. Test immediate three-finger recontact, 3→1 release and device removal during drag. Removal must cancel the drag, clear grabs and deliver zero drops. Recreate the pad and verify its profile. Add four-finger navigation in S06 and lock during drag in S07.

### Reproduce a failure

On failure, save the seed, minimized trace, commit, lockfile hash, device descriptor, client events, `yam` revisions and frame IDs in CI. Use synthetic images for pixel diffs. `nix develop -c cargo xtask replay <trace>` replays policy events locally. Rerun raw device traces in the VM. Debug interactively with the nested backend and `WAYLAND_DISPLAY="$test_socket" foot`.

**Handoff.** Keep setup in `README.md`, contracts beside code and regressions in tests. Send one message per assignment with the task, paths, base → candidate, checks, evidence link, reviewer verdict and next action.

Mark missing runner or hardware results as pending. For native evidence include kernel, driver, device model, mode, scale and signal depth. The leader dispatches the next eligible task from the verdict.

### Feature inventory index

Count feature rows from one within each section of the feature plan. For example, §5 (1–3, 12) covers the three drag rows and per-device configuration. S00.4 defines the acceleration curve and S02.4 connects it to libinput.

| Stage | Rows | Inventory section and row numbers |
|---|---:|---|
| S00 | 1 | §11 (1) |
| S01 | 1 | §12 (1) |
| S02 | 8 | §5 (1–3, 12) · §9 (1–2) · §12 (4, 6) |
| S03 | 3 | §5 (15) · §9 (8) · §12 (8) |
| S04 | 5 | §8 (6, 12) · §9 (9–10) · §10 (7) |
| S05 | 25 | §1 (1–2, 4, 6, 11–12, 14–16) · §2 (1–8, 10–11) · §3 (1–3, 12–13) · §9 (3) |
| S06 | 28 | §3 (14–15) · §4 (1–3) · §5 (4–8, 10–11) · §6 (1–4, 7–9, 12–13) · §8 (1, 3–5, 8, 10–11) |
| S07 | 29 | §6 (10) · §7 (1–7, 10) · §8 (9) · §9 (14, 18) · §10 (3) · §11 (2–10, 12–14) · §12 (2–3, 7, 9) |
| S08 | 27 | §1 (3, 5, 7, 9–10, 13) · §3 (4–9) · §4 (4, 6–7, 9–10) · §5 (9, 13) · §6 (5–6) · §7 (8–9) · §8 (2, 7, 13) · §11 (11) |
| S09 | 9 | §6 (11) · §10 (1–2, 4–6, 8, 10) · §12 (5) |
| S10 | 5 | §9 (5–6, 12, 16–17) |
| S11 | 12 | §1 (8) · §2 (9) · §3 (10–11) · §4 (8) · §5 (14) · §9 (4, 7, 11, 13, 15) · §10 (9) |
| Excluded | 2 | §4 (5) · §11 (15) |
| **Total** | **155** | **153 assigned and 2 excluded** |
