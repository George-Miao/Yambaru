# Changelog

Changes by [delivery item](docs/TODO.md). Unreleased unless dated.

## [S11](docs/TODO.md#s11) - Specialist features

- **S11.1** Added deck layout, grouped workspace switching, tiled scratch space and terminal replacement with restoration of the original slot.
- **S11.2** Added tablet mapping, pressure and tilt, plus desktop magnification that leaves captures unzoomed.
- **S11.3** Added per-display SDR ICC profiles, privacy-filtered presentation mirrors and private virtual outputs with opt-in capture.
- **S11.4** Added optional asynchronous flips, render GPU selection with fallback and revocable DRM leases for non-desktop connectors.

## [S10](docs/TODO.md#s10) - Performance and gaming

- **S10.1** Added per-output timing, an opt-in FPS counter and motion comparisons with niri and Hyprland. Removed an extra refresh wait after a flip. Focus, swaps and workspace return now reuse unchanged tiles without a new resize wait. Fullscreen and maximize changes still wait for the client.
- **S10.1** Partial Vulkan redraws now copy only unchanged regions of the previous frame. The desktop skips that copy at 99% damage or above.
- **S10.1** KMS can present fenced GBM buffers without disturbing the fallback display buffers on a rejected commit.
- **S10.1** Repeated swipe updates now move the existing layout instead of recalculating window sizes. An idle client can return on release without replying again.
- **S10.1** `yam snapshot` now reports confirmed flip intervals and separates GPU rendering, packed readback and CPU display copies under each output's `timing`. Costs are in microseconds. Missing stages are omitted.
- **S10.1** Vulkan can write SDR and HDR display codes directly to dedicated linear display buffers, without reading the packed image back to the CPU.
- **S10.1** Eligible displays can now render the next desktop frame while a flip is pending. Input and client feedback still follow confirmed flips. `timing.gbm` identifies shared display buffers; unsupported paths keep the CPU copy.
- **S10.1** On supported drivers, compatible linear DMA-BUFs from the same GPU can be copied into private textures without passing pixels through the CPU. Other clients keep the existing upload path.
- **S10.1** Workspace slides reuse unchanged window groups while wallpaper, overlays and the cursor stay live. Changing content and overlapping layers that could lose HDR detail render live instead.
- **S10.1** Foreground comparisons save confirmed timing at focus and after each action settles. Frame pacing is evaluated against each display's refresh interval. Machine-specific results stay outside the repository.
- **S10.1** Scrolling a window under a stationary pointer no longer discards the next rendered frame just to tell the client its new pointer coordinates.
- **S10.1** The FPS counter starts a new sample when motion reaches the display, so a pause before scrolling no longer lowers the reading. Stalls during motion still count, and output timings retain idle gaps.
- **S10.1** At fractional scale, workspace swipes and animations now move both pages by whole display pixels. Cached windows, live windows, menus and pointer hits share one edge, including beside a panel.
- **S10.1** Cursor movement, repeated swipe updates and new pixels in an unchanged window no longer wake unrelated displays. A window that changes its layout still replaces an outdated frame.
- **S10.1** Growing a window reuses larger Vulkan images instead of replacing them every 64 pixels. Under memory pressure the renderer can fall back to the size needed for the current frame.
- **S10.1** A browser that requests a frame before attaching its pixels can now repaint just the changed area. Skipped buffer updates still force a repair.
- **S10.1** A browser can request its next animation frame separately from sending pixels without wasting a refresh. New pixels queue behind an already rendered view when the child surface and input regions are unchanged. Input and layout changes can still replace that view.
- **S10.1** Window and workspace animations on fixed-refresh displays now use the expected display time, including when a frame is prepared ahead. Frame callbacks and input still follow confirmed flips.
- **S10.1** On supported displays, KMS can queue shared Vulkan frames before the GPU finishes. The display waits on the producer fence. CPU copies, captures and unfenced frames still wait for completion. A busy display retries at its own refresh interval.
- **S10.2** Added opt-in direct scanout for eligible fullscreen SDR buffers, variable refresh, color temperature controls and a shortcut to release pointer constraints.
- **S10.2** The dual-display test waits for direct scanout to finish re-enabling before starting the next buffer's display deadline.

## [S09](docs/TODO.md#s09) - Compatibility and sharing

- **S09.1** Added optional rootless XWayland, menus, clipboard exchange, copy-only file drops and capture exclusions by window class.
- **S09.2** Added approved monitor and window sharing over PipeWire, with source switching, privacy filtering and revocation on lock or source loss.
- **S09.3** Added separately authorized background shortcuts and time-limited assistance for the focused window. Both are off by default.

## [S08](docs/TODO.md#s08) - Layouts and workflows

- **S08.1** Added vertical strips, tabs, grids, monocle, recursive splits and size presets. Switching layouts preserves window order and sizes.
- **S08.2** Added minimize and restore, simulated fullscreen, pinned and sticky windows, and named or pooled scratchpads.
- **S08.3** Added keyboard and touch navigation, hot corners, shortcut help, modes, accessibility announcements and window and color pickers.

## [S07](docs/TODO.md#s07) - Desktop session

- **S07.1** Added TOML and Nix configuration, includes, shortcuts, window rules and per-display fractional scaling. Invalid reloads keep the previous settings.
- **S07.2** Added an optional login session, NixOS and Home Manager modules, `yam desktop`, Waybar output and guarded trials that return to the original login.
- **S07.3** Added trusted panels, decorations, clipboard and selection support, output power management, idle inhibition and SDR screenshots.
- **S07.4** Added manual and idle session locking. Input and capture stay blocked if the locker exits or a display reconnects.

## [S06](docs/TODO.md#s06) - Navigation and input

- **S06.1** Added four-finger panning and workspace switching, a live overview and cancellable gestures.
- **S06.2** Added numbered workspace and column controls, keyboard moves, drag and share, and modal focus handling. Removed workspace and control labels from windows.
- **S06.3** Added per-window keyboard layouts, configurable repeat, shortcut inhibition and device settings. Held keys survive reloads without firing shortcuts on unplug.
- **S06.4** Added window styling, reduced motion and spring transitions. Workspace changes slide both pages together and fullscreen no longer compresses the incoming image.
- **S06.4** Windows now enter from the edge and scroll out with their neighbors instead of appearing or disappearing at the destination.
- **S06.4** Expanding a half-width tile no longer squeezes it to half height when the wider client buffer arrives early. Painting and pointer hits follow the same edges through the resize.

## [S05](docs/TODO.md#s05) - Workspaces and windows

- **S05.1** Added dynamic workspaces, shared tags and output affinity across hotplug.
- **S05.2** One visible placement controls client size, scale and input. Clicking a preview transfers control without passing the click to the client.
- **S05.3** Added scrolling columns, master-stack, floating, maximize and fullscreen with layout restoration.
- **S05.4** Delayed resizes keep the last committed content visible. Pointer coordinates and popup placement follow displayed geometry.

## [S04](docs/TODO.md#s04) - Color, effects and capture

- **S04.1** Added mixed sRGB and PQ composition with configurable SDR reference white.
- **S04.2** Added reloadable WGSL panels and private SDR exports. Protected pixels are excluded before blur and capture.
- **S04.3** Added per-monitor color policies and live reference-white changes. `yam snapshot` distinguishes requests from confirmed signals and reports SDR fallback.

## [S03](docs/TODO.md#s03) - Rendering (2026-12-25)

- **S03.1** Added Vulkan composition of SHM and linear DMA-BUF clients with a software fallback at startup.
- **S03.2** Added implicit and explicit synchronization. Buffers are released only after the last read or scanout use.
- **S03.3** Outputs present independently. Presentation feedback follows confirmed flips and `yam snapshot` reports `native.outputs` instead of `native.output`.

## [S02](docs/TODO.md#s02) - Native display and trackpad

- **S02.1** Added native DRM sessions, VT switching, hotplug recovery and a reusable Linux trial runner.
- **S02.2** Added native three-finger drag, selection, window moves and file drops. Tap and drag can be changed independently.
- **S02.3** Fixed lost motion at fast drag onset and separated four-finger navigation from dragging.
- **S02.4** Pointing and dragging use the same calibrated acceleration curve. `yam snapshot` reports calibration and fallback.

## [S01](docs/TODO.md#s01) - Wayland and IPC

- **S01.4** Upgraded to Compio 0.20.0-beta.2. Yambaru, `yam` and fixtures require Linux `io_uring`. Removed `--driver` and the polling fallback.

### 2026-12-25

- **S01.1** Added headless and nested sessions for XDG clients, popups, subsurfaces, cursors, callbacks and relative motion.
- **S01.2** Added authenticated local IPC and `yam version`, `snapshot`, `subscribe` and `test-action`.
- **S01.3** Added ordered revisions, resynchronization after gaps and settlement of accepted actions on shutdown.
- **S01.4** Integrated Wayland readiness, IPC and timers with Compio.

## [S00](docs/TODO.md#s00) - Build and foundations

- **S00.1** Added the pinned `rust-analyzer` and Rust sources to the development shell for omp.

### 2026-12-25

- **S00.1** Pinned the Nix shell, stable compiler and nightly formatter. Centralized shared Rust dependencies in the workspace.
- **S00.2** Added `yambaru --probe` for input, protocols, Vulkan and optional DRM capability checks.
- **S00.3** Added deterministic replay, private Wayland clients and virtual display and input fixtures.
- **S00.4** Added resolution-aware trackpad acceleration with fractional motion and per-device history.
