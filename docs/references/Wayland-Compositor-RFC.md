# A Rust Wayland compositor with dynamic workspaces, three-finger drag and HDR

**Design proposal · 25 December 2026 · Linux / Wayland**

Open a browser manual beside Zed. Tag the manual `docs` and include that tag on a second workspace where the terminal uses a master–stack layout. The same page follows both tasks, with a different size and position in each. Drag text from the page using three fingers. Use four fingers to move through the workspace. An HDR video behind a translucent panel should retain its highlights while the panel, editor and pointer stay at a comfortable brightness.

That sequence defines the product. The first usable session should demonstrate it with real Wayland clients, a touchpad and an HDR display.

## 1. Decisions

| Area | Proposed decision | Reason |
|---|---|---|
| Foundation | Rust with [Smithay](https://github.com/Smithay/smithay) and [calloop](https://docs.rs/calloop/latest/calloop/) | Reuse Wayland, seat, session and device infrastructure. Keep desktop policy independently testable. |
| Desktop | One home workspace per window, optional tags, workspace-local layout records | A window can participate in multiple projects without acquiring multiple client identities. |
| Interaction | Native libinput three-finger drag. Four fingers navigate. | Selection, file dragging and window movement all use the ordinary pointer path. |
| Graphics | Project-owned scene and Vulkan renderer through [ash](https://docs.rs/ash/latest/ash/). A small DRM/KMS adapter owns presentation. | The same color pipeline serves custom effects, HDR monitors, SDR monitors and sharing. |
| Shell | Waybar, launcher, notification daemon, idle manager and lock UI as separate clients | Keep input, focus, capture policy and output presentation in the compositor. |
| Integration | Versioned actions, snapshots and event subscriptions over a Unix socket. TOML configuration with an equivalent typed Nix surface. | Keyboard bindings, scripts and the bar share one vocabulary and one state model. |

**Backend boundary.** Smithay is a good place to terminate Wayland objects. Its [color protocol work](https://github.com/Smithay/smithay/pull/1143), [color rendering work](https://github.com/Smithay/smithay/pull/982) and [Vulkan renderer](https://github.com/Smithay/smithay/pull/2165) have independent development timelines. Pin one compatible revision. Keep missing color protocol handlers and atomic connector properties in small adapters. Use a narrow patch if an upstream abstraction cannot carry the required state. There must be one owner of the atomic commit for each device.

The initial renderer experiment should evaluate [viewport-vulkan](https://github.com/codebam/viewport-vulkan) on the chosen Smithay revision. Accept it behind the rendering boundary only if it preserves linear floating-point intermediates, custom effects, explicit buffer lifetimes and output-specific transforms. Otherwise implement those passes directly in ash. [Jay](https://mahkoh.github.io/jay/book/hdr.html) provides a working Rust reference for per-output color policy.

## 2. The desktop model

Borrow [niri’s per-output workspace lists](https://niri-wm.github.io/niri/Workspaces.html), [Mango’s multiple tags](https://mangowm.github.io/docs/wm/window-management/rules/) and [per-workspace layout choice](https://mangowm.github.io/docs/wm/window-management/layouts/).

| Object | State it owns |
|---|---|
| Window | Stable ID, surface tree, home workspace, tag set, lifecycle, privacy policy and current interactive placement |
| Workspace | Stable ID, optional name, output affinity, included tags, layout state, scroll offset and focus history |
| Placement | One per window/workspace pair. Stores ordering, group membership, target geometry and floating position. |
| Output | Workspace list, active workspace, logical scale, mode, color policy, presentation clock and capability record |
| Seat | Keyboard and pointer focus, active grab, gesture sequence, pressed inputs and device profiles |

A workspace includes its home windows **plus** any window with at least one matching tag. Deduplicate by window ID. Apply hidden, minimized and scratchpad state after membership. Index membership by tag, keeping the layout order independent of hash iteration.

- **Workspace lifetime.** Keep one empty trailing workspace per output. A home window, explicit name or saved subscription keeps a workspace alive. A temporary tag view and its matches do not create permanent workspaces. Opening a window on the empty tail consumes it and appends one new tail.
- **Move, include and hide are different actions.** Moving changes home. Including a tag creates a local placement. Hiding a reference suppresses just that placement until explicitly restored. Removing a tag updates all subscribers. Closing the client closes it everywhere. Label these actions separately in the overview.
- **One interaction target.** If two displays show the same window, the active placement drives client size, preferred scale and preferred color feedback. The other fits a live, aspect-preserving preview into its own slot. Keep the current owner while visible. If it disappears, prefer the visible home, then the most recently used visible placement, with stable IDs breaking ties.
- **Taking control.** A click on a secondary preview transfers control and consumes that click. Keyboard focus can transfer it directly. Never replay a click into a resized client. Keep the old frame fitted until the new buffer arrives. During a pointer grab, drag-and-drop or modal popup, defer voluntary transfer. Loss of the target cancels or resolves the grab before recomputing ownership.
- **Hotplug.** Keep each disconnected output’s workspaces together on a surviving display. Restore by saved output identity unless the user moved them explicitly. Use a configured alias to disambiguate identical monitors. When all displays vanish, retain the session without a presentation target.
- **Short-lived surfaces.** Dialogs and popups follow the parent’s active placement. Do not make them independent workspace members or additional input targets. Account for every display actually showing a surface when sending output enter and leave events.

**Example.** Firefox lives in workspace A and carries the tag `docs`. B includes `docs`. On one display, switching A → B activates B’s placement. On two displays, A keeps control while B previews. Click B to transfer control. Removing `docs` from B returns control to A without reopening Firefox. If B is named it stays in place.

### Layouts

The core supplies ordered groups, size constraints, a logical work area and previous layout state. A layout returns rectangles, clipping, focus neighbors, insertion targets and its updated local state. It cannot touch clients or the GPU.

Start with a horizontal strip and master–stack. Give each strip column a remembered width and either a vertical split or tabs. New columns preserve existing widths. Generalize the scrolling axis for vertical strips. Expose master count and ratio, then add recursive splits, monocle, deck and grid. Preserve a separate state per layout. Switching back restores the surviving columns, widths and scroll anchor, inserts new windows once and discards dead IDs.

In a vertical strip, four-finger vertical movement pans the strip and horizontal movement changes workspaces. Show the axis in the overview and bar. A fixed-axis preference may instead keep vertical workspace navigation and assign vertical panning to a modifier.

## 3. Three-finger drag

The user-visible contract is the ability to select text, drag a file, move a browser tab and drag a title bar without holding down a physical button. The configuration follows the separation in [niri PR 4539](https://github.com/niri-wm/niri/pull/4539).

| Input | Default owner and result |
|---|---|
| Three fingers moving over content | [Native libinput drag](https://wayland.freedesktop.org/libinput/doc/latest/drag-3fg.html) produces button and motion events. Deliver through the normal pointer grab. |
| Three fingers on a client title bar | The client can request an interactive move or resize using the originating serial. |
| Mod + primary drag, including a recognized three-finger drag | The compositor moves the window from anywhere. Show insertion targets and autoscroll near edges. |
| Four-finger swipe | Lock to the dominant axis after a short threshold. Pan or change workspaces with live movement. Commit on release and roll back on cancellation. |
| Four-finger pinch inward or Mod + O | Enter overview. Inside it, two-finger scrolling navigates and a primary drag reorders. |
| Two fingers outside overview | Ordinary client scrolling and pinch behavior. |

At startup, hotplug, resume and configuration changes, query the device and apply its [native drag setting](https://docs.rs/input/latest/input/struct.Device.html). Report requested and effective settings independently. Defer mode changes until an ongoing interaction ends. Devices with insufficient touch points retain drag where available and use the keyboard or Mod + middle-button pan for navigation.

**The fast-swipe edge case matters.** [libinput 1.31 introduced fast swipes](https://mail-archive.com/wayland-devel@lists.freedesktop.org/msg44047.html) even when drag is enabled. Reserve three-finger swipes by default. Consume any such swipe without a desktop action. This prevents an unintended workspace switch, though some fast attempts may still miss the drag. Avoid a second recognizer inventing button events after classification. Respect libinput’s lift and re-contact timing.

Track pointer grabs separately from [gesture sequences](https://wayland.freedesktop.org/libinput/doc/latest/gestures.html). Once a gesture goes to a client or the shell, keep that owner through end or cancellation. Check the originating surface and serial for [drag-and-drop](https://wayland.app/protocols/wayland) and [interactive move or resize](https://wayland.app/protocols/xdg-shell). Reconcile pressed buttons on removal, lock and suspend. No stuck button and no release delivered to an unrelated surface.

## 4. Runtime and frame ownership

```mermaid
flowchart TD
    A["Wayland commits and input"] --> C["Single state owner"]
    B["Bindings, rules and IPC"] --> C
    C --> D["Membership and layout"]
    D --> E["Configure tracking and scene snapshot"]
    E --> F["Target visibility and color plan"]
    F --> G["Vulkan passes"]
    G --> H["DRM atomic presentation"]
    G --> I["SDR screenshot or PipeWire stream"]
    F --> J["Eligible direct scanout"]
    J --> H
    H --> K["Presentation feedback and buffer retirement"]
    I --> K
```

1. **Serialize policy.** One event-loop thread owns Smithay objects, input and layout state. A render worker owns Vulkan resources and accepts immutable frame descriptions. GPU completion and display events return to the event loop, which alone issues KMS commits. Every action has the same validation path. Record the old revision, event, resulting revision and decisions for deterministic replay. Keep file I/O, shader compilation and expensive profile generation off this thread.
2. **Commit layout transactions.** Coalesce changes, send each affected client its newest requested size and track the [configure serial acknowledged by the subsequent commit](https://wayland.app/protocols/xdg-shell). An acknowledgement alone does not mean pixels are ready. Present coherent geometry when ready or after a bounded deadline, fitting late buffers into their slots. Pure scrolling changes transforms without resizing clients.
3. **Schedule per output.** Build immutable snapshots for dirty outputs at their own deadlines. Hit-test against the displayed transforms. Coalesce obsolete unsent snapshots. A slow capture stream or 60 Hz screen must not throttle a faster output. Keep GPU waits out of input dispatch.
4. **Retire by use.** A surface commit can feed a display, a second preview, a capture and an animation. Respect [acquire and release points](https://wayland.app/protocols/linux-drm-syncobj-v1). Track each GPU read, copy and active scanout. Retire a scanout buffer only after it has been replaced or disabled. Release an unused superseded commit promptly. Keep only compositor-owned copies for effects that outlive the client.
5. **Present once per target.** Track presentation timestamps and discarded commits through [presentation feedback](https://wayland.app/protocols/presentation-time). Select the active placement as the pacing source where visible. Secondary previews reuse available content.

## 5. HDR and custom effects

The initial target is a windowed HDR10 client beside an SDR editor on one HDR monitor, with an SDR monitor and an SDR recording active simultaneously. HDR must keep working under blur, transparency and an overview animation.

| Stage | Contract |
|---|---|
| Surface commit | Latch buffer, damage, synchronization, [image description and rendering intent](https://wayland.app/protocols/color-management-v1), [alpha and YCbCr representation](https://wayland.app/protocols/color-representation-v1) together. Treat untagged content as sRGB. |
| Import | Start with RGB shared memory and DMA-BUF. Negotiate [formats and modifiers](https://wayland.app/protocols/linux-dmabuf-v1). Add YUV only with range, matrix and chroma handling. Reject unsupported descriptions honestly. |
| Decode | Normalize alpha using its declared representation. For encoded premultiplied RGB, safely unpremultiply before transfer decoding, then premultiply in linear light. Zero alpha produces zero color. |
| Working image | Use linear BT.2020 primaries, D65, RGBA16F, premultiplied alpha. One working RGB unit represents 100 cd/m² for neutral white. Retain negative gamut excursions and values above one until target mapping. |
| Composition | Convert tagged PQ to absolute light. Map ordinary SDR white by target policy. Apply geometry, shadows, blur and custom effects in linear light. Use separate cache entries for different white levels and privacy policies. |
| Destination | Map gamut and luminance once per destination. For HDR10 use BT.2020/PQ and a tested 10-bit format. For SDR use the target’s SDR curve and gamut. Dither where reducing precision. |

**Output policy.** Allow `sdr`, `auto` and `hdr` per display. Auto selects HDR at connection time only for a verified capable display and pipeline. Avoid modesets when focus changes. Default SDR white on HDR to an adjustable 203 cd/m². Keep tagged PQ luminance independent of the SDR brightness slider. The [Wayland color protocol](https://wayland.app/protocols/color-management-v1) describes PQ reference white and Windows scRGB separately. For Windows scRGB, 1.0 neutral white maps to 80 cd/m², or 0.8 working units. Add this encoding once extended linear values pass the reference tests.

**KMS transaction.** Intersect sink capability, GPU render-target support, plane formats and output bandwidth. Prepare a complete frame with mode, framebuffer, plane, connector colorspace, HDR metadata and bit-depth constraint where available. Run [atomic test-only](https://docs.kernel.org/next/gpu/drm-uapi.html), then commit the real state. Verify presentation. The [max bpc property](https://docs.kernel.org/gpu/drm-kms.html) sets an upper bound. Verify the actual signal separately. A failed HDR transition retains the previous valid state where possible while preparing a fresh SDR frame with cleared HDR metadata and restored color properties. Report the specific failure. Revalidate on hotplug and resume.

**Effects contract.** Support local WGSL modules through [Naga validation](https://docs.rs/naga/latest/naga/) and [SPIR-V generation](https://docs.rs/naga/latest/naga/back/spv/). Start with a per-window fragment hook for open, close and resize. Inputs are bounded textures, logical size, scale, progress, time, reference white and an optional sanitized backdrop. The compositor owns the final transfer function. Each effect declares sampling radius, extra draw bounds and time dependence. Expand damage accordingly. Fall back to full damage for an unknown bound. Keep the last good pipeline on reload errors. Built-in blur uses reduced-resolution passes. Cache static wallpaper blur separately.

**Color acceptance.** For the first target, keep neutral grays and SDR white stable when an HDR window opens. Preserve chromaticity below the destination limit. Apply a smooth luminance shoulder to compress highlights above the target range, followed by gamut compression. For SDR capture, reserve a small amount of headroom above diffuse white and compress bright highlights into it. Apply the selected target curve to the whole permitted scene. Compare a tagged test ramp against a CPU reference with identical settings. A connector reporting HDR only verifies the signaling portion.

**Direct scanout.** Enable only after color correctness is established. Require equivalent geometry, color, synchronization, cursor, privacy and capture behavior. Start by disabling direct scanout for capture, secondary previews, output conversion or active effects. Composite the cursor while hardware cursor color behavior is uncertain. Expose the reason for every fallback.

## 6. Sharing, integration and policy

- **Privacy before effects.** Build a permitted scene for each destination before thumbnails, backdrop blur or shaders sample anything. A private surface becomes an opaque placeholder in a capture, including its secondary placements and transient surfaces. Invalidate prior blur, preview and animation caches when policy changes. Never let a capture reuse a less restricted intermediate.
- **Capture.** Start with SDR PNGs and SDR [portal and PipeWire streams](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.ScreenCast.html). Keep a dynamic stream ID while the user swaps the authorized source. Clear to black on source loss or revoked access. Use the same visibility rules for [image-copy capture](https://wayland.app/protocols/ext-image-copy-capture-v1). HDR capture waits for end-to-end metadata negotiation.
- **Session lock.** Revoke normal input, blank capture and invalidate previews. Present a lock surface or opaque fallback on every output, including hotplugged displays, before confirming [session lock](https://wayland.app/protocols/ext-session-lock-v1). Stay locked if the locker exits unexpectedly.
- **Rules.** Evaluate placement rules on mapping. Evaluate appearance, capture, focus and performance policies on state changes. A title change must not unexpectedly move a window home. Report which rule won. Reject conflicting gesture ownership and invalid references on reload. Preserve the previous configuration on failure.
- **Bar and IPC.** Expose ordinary workspaces through [ext-workspace-v1](https://wayland.app/protocols/ext-workspace-v1). Send tags, active placements and layout names through a separate JSON subscription suitable for Waybar. Snapshot plus ordered deltas carry a revision. A gap requests a fresh snapshot. Surface IDs remain private to the protocol adapter. Provide a typed Rust client, a CLI and NixOS and Home Manager modules.

### What to inspect at runtime

The compositor should be able to explain its decisions. The input inspector reports the requested and effective drag mode, the last gesture classification and the grab owner. The window inspector lists home, included tags, winning rule, placement IDs and the last configured and committed sizes. The output inspector reports the render format, color space, pending modeset, measured presentation intervals and reason for compositing. Keep typed text and client pixels out of ordinary traces.

## 7. Delivery gates

| Gate | Deliverable | Evidence required |
|---|---|---|
| A · Prove the backend | Native seat and an end-to-end Vulkan/KMS color experiment | Real text selection and file drag. One tagged PQ client and one SDR client. A custom effect on the HDR scene. Correct SDR readback. Deliberately fail one HDR switch and recover. |
| B · First usable session | Dynamic workspaces, tags, independent placements, scroller, master–stack, Waybar, overview, input methods, session lock, SDR capture | Execute the opening workflow. Repeat on one and two outputs. Exercise a stalled client, monitor disconnect, lock and resume. |
| C · Daily use | Rules, scratchpads, tab groups, extra layouts, X11 bridge, sharing, effects and measured fast paths | Capture an HDR desktop into an SDR stream. Verify no protected pixels in blur or previews. Compare direct scanout against composition and inspect frame timing. |
| D · Extended compatibility | Specialized layouts, multi-GPU, calibration, virtual displays, optional shell features | Enable each feature after its own hardware or interaction tests. Preserve earlier behavior with replay tests. |

**Test strategy.** Use generated event sequences for tag membership, focus, delayed commits, client destruction and hotplug. Assert unique ownership, one placement per pair, one active target per window at most, a reachable focus and exactly one release of each outstanding buffer-use obligation. Compare GPU test patches to a CPU reference. Check sRGB white at 203 nits, a 1,000-nit PQ patch, zero alpha and a 50% white-over-black blend at 101.5 nits before output mapping. Keep HDR metadata, actual panel behavior and screenshot pixel checks as distinct tests.

Use the Framework touchpad for the input matrix and the Radeon desktop with a verified HDR display for the color matrix. Record driver, display, mode, effective format, fallback reason and observed results. Record the laptop panel’s reported capability before running HDR tests.

**First milestone decision.** If either native pointer behavior or mixed HDR composition fails gate A, resolve that integration boundary before expanding layout coverage. The companion feature plan assigns all 155 comparison rows to a first delivery gate or an explicit exclusion.
