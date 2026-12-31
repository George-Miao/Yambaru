# Changelog

Changes are grouped by [delivery stage](docs/TODO.md) and use the same item IDs as the checklist. Open items and pending exit checks stay in the checklist.

## [S11](docs/TODO.md#s11) - Specialist features

### Unreleased

- **S11.1** Bind [`toggle-deck`](README.md#deck-layout) to keep a master visible while you cycle the right stack with Super+Up and Super+Down. Return with the same binding or Super+Space. [Master controls](README.md#master-count-and-width) keep the focused app selected as it moves between columns. Deck remembers its count and width separately from master-stack. The existing desktop stream and Waybar label follow the displayed layout. [Group selected displays](README.md#grouped-workspace-switching) to switch by workspace number together without moving windows between displays. Ungrouped displays stay independent. A late display cannot hold up the initiating display’s keyboard. Use a [tiled scratch workspace](README.md#tiled-scratch-workspace) for temporary work on one display. Toggle back to resume typing in the original window. Bind [`replace-terminal`](README.md#terminal-replacement) to open an app in the focused terminal’s slot. A failed launch leaves the terminal usable. Close the app to return to the same terminal, including after reconnecting a display.

## [S10](docs/TODO.md#s10) - Performance and gaming

### Unreleased

- **S10.1** [Measure native frame rates](README.md#native-presentation-rate) with `arm --cadence` and `cadence`. Compare small and full redraws using confirmed presentation times, then return to the original login. Add `--dmabuf /dev/dri/renderD128` to measure a GPU-backed client instead of shared memory. The trial checks the presenting card and keeps both samples intact if the host is slow.
  - Use `yam snapshot` for the output rate, latest interval, renderer and display card (`drm_primary`). The optional [FPS counter](README.md#frame-rate) is hidden by default. Enable `desktop.show_fps = true`. Captures exclude it.
  - Small updates now reuse displayed pixels and avoid full screen copies on unrotated Vulkan outputs. Shared-memory clients avoid a redundant copy. Windows with several surfaces, including Tern, no longer repaint the whole window just to acknowledge unchanged frames. GPU-backed clients on supported x86-64 machines spend less time waiting for buffer copies.
  - On the Framework at 120 Hz and 170% scale, the initial trials measured about 60 FPS with shared memory and 14 to 17 FPS with GPU buffers. [Medians of three repeat trials](docs/TODO.md#s10) were 118 and 113 FPS for small and full shared-memory updates, and 81 and 60 FPS for GPU updates. Further [frame pacing and latency work](docs/TODO.md#deferred-scope) is deferred.
  - `cargo xtask render` reports input, CPU and GPU timings and missed deadlines per output. The wire guest measures scrolling, SDR capture and a slow subscriber on virtual 120 Hz PQ and 60 Hz SDR outputs. Split rotation checks distinguish an intermediate frame from the final keyboard target. Set [background callback limits](README.md#hidden-window-callbacks) by app ID in the window scene lab. Limits range from 1 to 30 fps. Unlisted hidden windows stay paused. A callback does not count as a presentation.

- **S10.2** [Variable refresh](README.md#variable-refresh) is opt-in per monitor. Set `vrr = "always"` or `vrr = "fullscreen"` and reload. Unsupported outputs stay at fixed refresh. `yam snapshot` shows the last verified state and why a request did not take effect. A frame that fails verification no longer leaves the previous window clickable.
  - Enable [direct scanout](README.md#direct-scanout) per monitor with `direct_scanout = true`. Eligible fullscreen apps can supply the display buffer on neutral, scale-1 SDR outputs. `yam snapshot` reports whether the last flip was direct and why a request fell back. The setting defaults to off.
  - Composition preserves all 256 RGB channel values for a matching fullscreen image. Screenshots wait for a composited replacement. Marking a window private preserves its local colors and masks the entire window in the exported image, even if the app stops drawing.
  - [Adjust display temperature](README.md#display-temperature) per monitor without restarting. Use `temperature_kelvin` from 2000 to 10000 or leave it at 6500 for no change. Screenshots and live streams keep the original colors.
  - Super+Escape now releases a locked or confined pointer, even when a game inhibits shortcuts. Scaled windows can no longer pull the pointer across a gap in an input region.

## [S09](docs/TODO.md#s09) - Compatibility and sharing

### Unreleased

- **S09.1** Set `desktop.xwayland = true` to run [X11 applications](README.md#optional-x11-applications) alongside Wayland clients. The bridge starts on demand. The setting is off by default and changes require a restart. X11 clients share one X server and are not isolated from each other.
  A new X11 window can now show its first frame even when its Wayland surface arrives before the X11 message. Remapping keeps keyboard events with the right window. Resize requests no longer expose a frame that the app has not committed.
  The installed guest checks that X11 menus appear above their window, Escape cancels, arrow keys and Enter choose an item and typing returns to the window, including after restarting the bridge. It verifies clipboard text in both directions between an X11 application and a native Wayland terminal.
  The mixed-scale login check follows one X11 window across 125% and 100% displays, including unplug and return. Geometry and clicks scale with the display. Applications that use one global DPI may show smaller text on the denser display.
  Drag files between compatible Wayland and X11 apps in either direction with Copy. The bridge passes a URI list of up to 64 KiB only after a drop. Another drag cannot replace an accepted transfer. Hiding the target or losing the X server cancels a pending transfer.
  Use the exact, case-sensitive X11 window class in `scene.private_apps` to exclude matching windows from captures. A privacy reload leaves local input working.
- **S09.2** [Share a monitor or window](README.md#optional-screen-sharing) over PipeWire at up to 15 fps in SDR. Nothing is selected until you choose a row. The approval dialog stays visible over a fullscreen app. A red border marks the display before video starts. Newly opened windows can appear in a monitor stream. A paused stream can resume. To end sharing or cancel a prompt, press Super+Shift+S by default. Locking, leaving the seat or changing displays also cancels sharing.
  Bind [`switch-sharing`](README.md#switch-an-active-share) to choose a different source of the same kind during a call. The receiver gets black video until you approve a new source. Cancelling ends the stream.
  The Firefox login check follows a tagged terminal through browser permission, system approval, a switch to a second window and Stop. Repainting either window after Stop produced no new colored video. Losing the sharing service closes the session instead of leaving an idle receiver.
  A window grant now excludes other public windows and the pointer. Hiding or protecting the selected window ends that grant. Reopening a window under the same number does not restore access.
  Changing which applications are protected cancels the prompt or stream. A new share requires fresh approval. This cannot recall frames already delivered. Reordering or repeating the same app IDs leaves the chooser or stream open without granting new access.

- **S09.3** [Background shortcuts](README.md#background-shortcuts) let a focused native app bind named actions such as push-to-talk for later use in the background. Authorize each action in your profile and bind `stop-global-shortcuts` to revoke access. This is independent of screen sharing and off by default.
  [Window assistance](README.md#window-assistance) lets you authorize a trusted local navigation helper for the focused Wayland window. It is off by default. Use physical input to take over. A grant ends on focus loss, lock, permission withdrawal, helper exit or after five minutes. It cannot click, type text, change focus or control other windows.

## [S08](docs/TODO.md#s08) - Layouts and window workflows

### Unreleased

- **S08.1** Bind column swaps, first and last, row moves, centering, ten percentage point sizing and focus between floating and tiled windows. [Super+G](README.md#desktop-quickstart) fits tiles into a grid on the keyboard workspace. Super+Shift+M shows one tile beneath your floating windows. Super+Left and Super+Right cycle tiles in monocle. Repeat either layout shortcut or use Super+Space to return. Both layouts keep their own order. `yam desktop` and Waybar report `grid` or `monocle` when shown.
  In scrolling columns, [Super + \[ and Super + \]](README.md#desktop-quickstart) stack the focused tile below its neighbor or separate it at its saved width. Other layouts and shared copies stay in place.
  [Super+R and Super+Shift+R](README.md#desktop-quickstart) cycle column width and row height. Super+W temporarily fits a column to the work area. Super+Ctrl+R lets all its rows share the space automatically.
  [Super+Tab](README.md#desktop-quickstart) switches a split column to tabs and back. Super+Up and Super+Down cycle its tabs. `yam desktop` reports the displayed tab position and Waybar shows it for the focused column.
  [Super+V](README.md#desktop-quickstart) switches to vertical scrolling. Swipe up or down with four fingers to pan and sideways to change workspaces. The overview and Waybar show the strip direction.
  [Super+B](README.md#desktop-quickstart) tiles the workspace in recursive splits. Super+Shift+B rotates the nearest split and Super+Ctrl+B cycles its proportions. Drag to an edge to split a tile there or resize its divider with Super and the secondary button.
  Returning to a [layout](README.md#desktop-quickstart) after opening and closing windows preserves the order of surviving windows, the selected tab and saved row heights. A new window appears once in each layout.

- **S08.2** [Super+H](README.md#desktop-quickstart) minimizes the focused window and its shared copies. Super+Shift+H restores the latest one on the current workspace. `yam desktop` marks minimized placements and Waybar shows their count. Reloading cannot remove the last restore shortcut while windows are minimized.
  [Super+Shift+F](README.md#desktop-quickstart) gives an app fullscreen state inside its tile or float, without hiding other windows or the panel. It can also bring an already fullscreen game back into its window.
  [Super+T](README.md#desktop-quickstart) pins a window above other apps on its workspace, including fullscreen apps. Press it again to return the window to its previous layer. `yam desktop` marks pinned placements and Waybar counts them.
  [Super+Shift+T](README.md#desktop-quickstart) makes a window sticky on one display. Switching workspaces keeps a copy available without changing the home or duplicating an existing shared view. `yam desktop` and Waybar report sticky placements.
  [Super+Shift+Minus](README.md#desktop-quickstart) stashes a window or returns it to its original layout. Super+Minus shows or hides a scratchpad and Super+Ctrl+Minus cycles through the pool. `yam desktop` and Waybar distinguish stored and shown windows. Reloading cannot strand a scratchpad without recovery shortcuts. A quick second toggle now brings back the same window, including when a hide is already queued.
  Bind `scratchpad` with a name and a command to open a Wayland app on demand. Pressing the shortcut again shows or hides the same window. Duplicate presses during startup do not run the command twice. A failed launch leaves the workspace list unchanged and can be retried.

- **S08.3** In the [overview](README.md#workspace-lab-controls), press a visible workspace number to jump to it. Up and Down browse the cards, Enter confirms and Escape cancels. The keys stay out of the app and input method. `yam snapshot` reports the highlighted number when the labels are visible. A panel covering the numbers disables numeric jumps, but screen readers still receive the confirmed selection. Hold Alt and press Tab to [switch recent windows](README.md#switch-recent-windows) across the desktop, on one display, on one workspace or within one application. Escape cancels without moving focus. Optional [overview corners](README.md#overview-corners) open on the display under the pointer after a 300 ms hold. They stay off during fullscreen, presentation and private input. Press **Super + F1** to [search shortcuts](README.md#shortcut-help) by key, label, mode or trigger on the keyboard display. Escape closes help without running a command. Configure [named modes](README.md#named-shortcut-modes) to run a command or open a second list from a private keyboard menu. Escape cancels the sequence. Opt in to [screen-reader feedback](README.md#screen-reader-feedback) for workspace changes, focused windows and compositor dialogs without publishing titles, keys or labels. The provider leaves the accessibility bus while locked and returns after unlock. Enable `desktop.ipc_pick` at login to [choose a window](README.md#pick-a-window) from `yam pick-window`. Click to select, then press Enter to share its ID without changing keyboard focus. Enable `desktop.ipc_pick_color` separately to [preview a pixel](README.md#pick-a-color) with `yam pick-color`. Press Enter to share just the displayed sRGB value. The result matches a masked output screenshot, including on HDR displays.
  [Touchscreens](README.md#touchscreen-mapping) send native touches without moving the pointer. Assign a device to an output by path or name. Each finger stays with its original surface as windows move. Locking or losing the device, display or surface cancels the affected touch sequence.
  In the [overview](README.md#workspace-lab-controls), slide two fingers to browse, tap a workspace to open it or drag one tile onto another in the same card. Releasing a swipe never activates the highlighted workspace.
  Hold **Super** and [double-click the secondary button](README.md#workspace-lab-controls) at a column’s side to fit it to the screen or restore its width. Use the top or bottom edge to reset row heights. Vertical strips swap the two actions.
  [Protected windows](README.md#output-color-and-protected-windows) stay out of captures and their blurred backgrounds during movement or app-ID changes. A public ID must be committed successfully and, on the desktop, displayed before those pixels can be shared.
  [Signal exports](README.md#one-shot-sdr-export) cancel if a captured window closes or becomes protected before the PNG is saved, even if it changes back immediately. A window that was already masked cannot cancel the file.
  [Screenshots](README.md#desktop-screenshots) cancel if a captured window becomes private or transient during a save, even briefly. [Monitor sharing](README.md#optional-screen-sharing) clears the pending frame and stops that stream if it loses permission before delivery.
  [Color selection](README.md#pick-a-color) cancels if a window that contributed to the preview becomes private, even briefly. This includes windows visible through a translucent one. Other windows changing privacy do not cancel the selection.

## [S07](docs/TODO.md#s07) - Desktop session

### Unreleased

- **S07.1** Set startup programs and keyboard shortcuts in a [desktop profile](README.md#desktop-quickstart). Commands run without a shell. An explicit binding list replaces the defaults. Profiles can include other files and set a per-output scale from 1 to 3 in steps of 1/120. Scale changes require a restart. Reloading keeps the previous settings on error and never reruns startup programs.
  Add `[[keyboard.extra_bindings]]` to keep the existing shortcuts while defining new ones. Home Manager accepts the same setting. A shortcut conflict in any active keyboard layout rejects the whole update.
  Desktop profiles and Home Manager accept `toggle-floating`, `toggle-maximized` and `toggle-fullscreen` as press-only actions.
  Use [`yambaru --check-config PATH`](README.md#check-desktop-settings) with the intended login package. It checks your desktop profile, includes and build support for X11 and monitor sharing without starting a session or running configured programs.
  Set [`desktop.rules`](README.md#initial-window-placement) to open an application on a selected monitor, on a fresh workspace or in a floating window. Changing the rules affects new windows only. `yam snapshot` can show the initial placement of the focused window without exposing its application ID or title.
  Override [application appearance](README.md#application-appearance) with `[[scene.window.rules]]` or the equivalent Home Manager list. Reloading changes open windows and previews without moving them. Pointer input follows the displayed corners.
  Reload [`scene.private_apps`](README.md#output-color-and-protected-windows) to protect open windows or clear the list with `[]`. Rejected changes keep the previous protection. A change to the set cancels pending SDR exports.
- **S07.2** Choose the [optional Wayland login](README.md#optional-wayland-login) or run `yambaru --native --desktop`. The NixOS module adds a login entry without changing the default. The Home Manager module can generate `yambaru/config.toml`. Super+Return starts foot, Super+Q asks the focused window to close and Super+Shift+Q exits. Plain `--native` still starts the basic session.
  Use [`yam desktop --watch`](README.md#desktop-status-and-waybar) to follow outputs, workspaces, tags, placements and focus without window titles or application IDs. `yam waybar` streams JSON for the keyboard output or a connector chosen with `--output`. Locking clears the desktop view and hides input and workspace details in `yam snapshot`.
  `yam snapshot` shows the [last gesture and current pointer grab](README.md#gesture-and-grab-diagnostics), including cancelled swipes and the handoff from a press to a file drag. Locking clears the gesture history.
  [Trusted panels](README.md#standard-workspace-lists) can display numbered workspaces per output with `ext-workspace-v1`. The list reports active and urgent workspaces and disappears during lock.
  Set `desktop.ipc_reload = true` at startup to allow same-user clients with access to the session socket to run [`yam reload`](README.md#reload-desktop-settings). A rejection keeps the previous settings. A `cancelled` result, timeout or lost reply leaves the outcome unknown. `SIGHUP` does not require this option.
  The optional ScreenCast portal requires both `programs.yambaru.portals.enable` in NixOS and `desktop.screencast` in the login profile. Both are off by default. Each stream supports one receiver at a time and requires PipeWire 1.6 or newer.
- **S07.3** Start [trusted panels and notification daemons](README.md#trusted-panels-and-notifications) with `desktop.shell`. Only these clients get layer-shell access. Panels above the overview remain clickable. Use `desktop.autostart` for ordinary apps. Wayland applications can exchange clipboard and primary selections, negotiate client-side window decorations and inhibit automatic locking while visible.
  Fullscreen now hides ordinary top panels on its own display. Overlay notifications and exclusive keyboard controls stay available. Maximized windows still leave room for panels.
  Super+Shift+P saves a [private SDR screenshot](README.md#desktop-screenshots) of the active output on Pixman or Vulkan without the pointer, panels or protected apps. No startup flag or portal is needed.
  Super+Ctrl+P captures only the focused window, excluding other apps even under translucent areas. Selecting a protected window saves nothing.
  Super+P opens the screenshot picker. Drag for a region, click an outlined window or press Enter for the output under the pointer. C includes the crosshair. Esc or right-click cancels.
  `desktop.clipboard_manager` can give one [trusted login command](README.md#optional-clipboard-manager) background access to both selections. It is off by default. Locking or leaving the desktop revokes outstanding offers.
  Bind [`toggle-presentation`](README.md#presentation-mode) to pause idle notifications and automatic locking. `yam desktop` and `yam waybar` report the pause. Manual locking, loss of the last active display or an accepted reload ends it.
  Set a [display timing](README.md#display-timing) per connector at login. `yam snapshot` reports the active resolution and refresh rate and explains a fallback to the default mode.
  `desktop.lock_display_off_seconds` enables [display standby](README.md#locked-display-standby) after confirmed lock coverage. Sleeping displays retain their workspaces. Wake input is consumed before the locker resumes.
  Set [rotation](README.md#display-rotation) per output at login. Pointer movement, lock screens and screenshots follow the rotated desktop. `yam snapshot` keeps the physical timing separate.
  Desktop profiles and Home Manager now accept [HDR per display](README.md#output-color-and-protected-windows). SDR remains the default. Screenshots and monitor sharing stay in SDR. A signal change cancels pending captures and requires fresh sharing approval.
- **S07.4** Super+L requests a [session lock](README.md#session-lock). Set `desktop.idle_lock_seconds` to enable automatic locking. The NixOS module configures swaylock PAM. Input and capture stay blocked if the locker exits, and the session retries. After a display reconnects, unlocking restores typing to the same window if it is still visible and in control. Check PAM before use. Locking on suspend is not automatic.
  [`yam lock`](README.md#lock-command-and-optional-sleep-hook) exits successfully only after the active desktop confirms an opaque cover on every display. An optional swayidle hook can request this before sleep. Check that logind granted the delay inhibitor. The system can still suspend if the hook fails or the delay expires.
  The idle-lock check no longer needs a logged-in desktop or opens a listener in the caller's runtime directory.
  `yam lock` can confirm an existing cover in standby. On wake, the locker receives keyboard input only after every display has shown a fresh cover.
  The installed login test now switches VTs inside the guest while locked. It checks that the same private locker returns, both status feeds stay hidden and the original application receives input only after unlock.

## [S06](docs/TODO.md#s06) - Navigation, input and animation

### Unreleased

- **S06.1** Four-finger swipes now follow the finger along one axis. Move horizontally to pan or vertically to switch one workspace on release. An inward four-finger pinch or Super+O opens live previews. Browse with two fingers, confirm with Enter or a click, or cancel with Escape. The [navigation checks](README.md#build-and-check) run headless and in a Linux VM without changing the installed desktop. Switching back to a workspace with opening animations now restores keyboard focus when the window first becomes visible.
  The integrated VM check confirmed one workspace switch on a complete swipe and none on cancellation or a three-finger file drag.
- **S06.2** [Numbered workspace bindings](README.md#moving-columns-and-workspaces) follow the keyboard output. Switch at a vertical edge, reorder a workspace or take a column with you. Super+arrows focus a neighbor or reveal an offscreen column. Super+drag moves, resizes or pans with the primary, secondary or middle button. Add Shift before a primary drag to share a window with the displayed tag instead of moving its home. Escape cancels. The compositor no longer covers windows with workspace numbers, tag names, `CONTROL`, `VIEW`, attention marks, presentation reminders or drag status text. Move and Share still show their drop targets while you drag. A new modal dialog now waits for an open popup to close before taking focus.
  Super+Shift+Page Up or Page Down moves the focused window to the previous or next workspace on its output and follows it without changing its tags. Moving by keyboard or drag no longer puts a window behind a maximized or fullscreen resident.
- **S06.3** Choose a global or per-window keyboard layout, repeat settings and shortcut cooldowns. Super+Escape restores shortcuts until focus changes. Native release shortcuts recheck the keyboard and focus before acting, without delaying key releases to applications. The Nix build also cancels shortcuts when Linux releases held keys before reporting a keyboard disconnect. The private input method keeps its popups with the active editor. The [devices guest](README.md#input-settings-in-the-devices-guest) exercises typing suppression, natural scrolling, handedness and lid and tablet switches. `yam snapshot` reports keyboard sources, pending release status and effective device settings. An unavailable setting is distinct from `false`. Older snapshots remain readable.
  Use the press-only actions `move-to-previous-workspace` and `move-to-next-workspace` to choose your own move shortcuts.
  Super+Shift+Space, Super+M and Super+F follow keyboard focus, not the pointer. A held key never toggles the window twice.
- **S06.4** In the [window scene lab](README.md#window-scene-lab), clicks follow the window you see, including its rounded corners. Set focus rings, shadows, opacity and dimming. Adjust transition timings or use reduced motion. Dragging still follows your fingers directly. A [window hook](README.md#window-hook) can change colors as windows open, resize and close. A rejected reload keeps the previous effect, keyboard repeat rate and background callback limits together.
  The navigation check now distinguishes the five-second display cleanup timer after unplug from an unwanted animation frame.

## [S05](docs/TODO.md#s05) - Window membership and placement

### Unreleased

- **S05.1** [Window tags](README.md#window-tags) now have optional shortcuts. Tag the focused window and subscribe another workspace to the same name. Removing the subscription leaves the original window at home.
  Super+Page Up and Super+Page Down switch workspaces. If closing the focused window removes its workspace, the next eligible window gets keyboard focus only after it appears on screen. Matching tags share a window across workspaces without duplicating it or moving its home. `cargo xtask workspaces` exercises the same policy without taking a native seat.
  Applications can finish processing a recent display announcement after unplug, even while the session is locked. Reconnecting the display creates a new output.
- **S05.2** Only one placement controls client size and scale. Click a preview to take control without sending the click to the application. Transfers wait for an active grab to finish.
- **S05.3** Super+Space switches between scrolling columns and master-stack. Bind [`increase-master-count`, `decrease-master-count` and `cycle-master-width`](README.md#master-count-and-width) to move the divider or change how many tiles sit on the left. Each layout remembers its own ordering and sizes. Floating, maximizing and fullscreen preserve the layout to restore on return.
  Press Super+M to maximize or restore and Super+F for fullscreen. Leaving fullscreen restores a previously maximized window. New windows opening behind it cannot block these shortcuts or claim focus on restore.
  Super+Shift+Space floats a window and returns it to its tile. Floating it again restores its last position and size on that workspace.
- **S05.4** The last committed image stays fitted while the client resizes. Pointer coordinates follow the displayed image, including after a scale or rotation change without a new buffer. Popups stay with the controlling placement. On a virtual desktop, a pending window no longer shifts pointer input away from the visible tiles before the layout is displayed.

## [S04](docs/TODO.md#s04) - HDR, effects and SDR capture

### Unreleased

- **S04.1** Vulkan sessions now display untagged sRGB and tagged PQ clients together. Color and alpha follow each buffer, with 203-nit SDR white by default. `yambaru-patches` presents a fixed editor reference and a switchable HDR ramp on an explicitly selected Wayland socket.
- **S04.2** Added local WGSL panels and one-shot SDR export. Start a native Vulkan session with `--export-sdr CONNECTOR`, then send SIGUSR1 for a private PNG. Protected windows and their transients stay out of the export, including its blurred backdrop. A failed effect reload keeps the previous panel.
- **S04.3** Added per-connector `sdr`, `auto` and `hdr` policies with SDR as the default. `yam snapshot` distinguishes the requested setting, render target and confirmed signal, and reports fallback reasons. A failed SDR restore stops that output and cancels pending exports. The Framework run confirmed SDR/XR24 only. The RX 6900 XT was skipped and link depth remains unmeasured.
  `yam snapshot` now reports `signal.settled` so a retained frame cannot be mistaken for completed HDR activation or SDR recovery. Locked displays can enter standby on either signal and require a fresh verified cover after wake.
  Reload `mode` or `white_nits` for one monitor without logging out. An active share stops and needs fresh approval. Wait for `signal.settled` and a new `presented_frame` before reading the result. A display without HDR support stays on verified SDR. Changing timing, rotation or scale still requires a new session.
  The [color checks](README.md#color-qualification) now compare an unchanged editor and tagged HDR ramp across live reference-white changes. They check the second display and separate SDR export as well as the main output.
  Compare saved `yam snapshot` pairs with independent analyzer readings using the [offline link reader](README.md#checking-recorded-link-readings). It reports inconsistencies without opening any display, seat or control socket.

## [S03](docs/TODO.md#s03) - Rendering and buffer lifetime

### 2026-12-25

- **S03.1** Added Vulkan composition for Wayland SHM and linear DMA-BUF clients with a software cursor and linear RGBA16F working images. Native sessions match the renderer to the DRM card and retain the SDR software path when no matching renderer is available at startup.
- **S03.2** Added implicit and explicit fence waits and per-commit releases. Shared buffers stay in use through their last read and scanout. The compositor withholds the DRM timeline protocol on kernels that cannot distinguish exports reliably.
- **S03.3** Outputs now present independently. `yam snapshot` reports `native.outputs` instead of `native.output`, with an empty list when no output is active. Presentation feedback follows confirmed flips, not frame callbacks. Fully covered commits wait for visibility or are discarded on supersession. Without an exportable fence, the compositor now checks for completion within the current refresh.

## [S02](docs/TODO.md#s02) - Native display and trackpad

### Unreleased

- **S02.1** Added `yambaru --native` for SDR output through libseat and DRM. `yam snapshot` reports the active connector, mode and last completed flip. Switching VTs during a repaint no longer ends the session when DRM withdraws access before the seat notification. The optional Linux [native smoke test](README.md#optional-native-smoke-test-linux) discovers the display and driver. After arming, use `run` once or `verify` for two trials with a desktop return after each. A failed first trial cancels the pair. Timeouts now distinguish a missing or stale flip, missing client focus and a pending tap setting, including whether the pad has applied it. Controllers predating `verify` refuse it without switching VTs. The runner stays armed without an idle timeout. Running and stopping need no sudo. On the Framework Laptop 13 Pro with Intel `xe`, an initial tap-off timeout was followed by two successful pairs at 2880x1920, 120 Hz. All four trials returned to niri without another login. A separate interactive Framework trial at 150% scale presented a focused terminal and returned cleanly to niri. The NixOS guest checks both touchpad and display-only operation, concurrent requests and caller disconnects.
  Select `arm --desktop` to check a focused workspace as well as scanout. Use `desktop-verify` to require desktop evidence in both trials. Basic and older runners refuse it without switching VTs. Plain `verify` still works in either mode.
  On the Framework Laptop 13 Pro, both desktop trials with `--require-pad` kept `foot` focused across tap-setting reloads and returned to the original niri login. This verifies the temporary test profile, not physical gestures.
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
- **S00.2** Added `yambaru --probe` for input calibration and drag support, Wayland color protocols, Vulkan DMA-BUF import and fences. Use `--probe --kms-stdin` with an open DRM descriptor to inspect KMS properties without opening a display device automatically. The three-finger fast-start probe reports its status and shim without a development milestone.
- **S00.3** Added `cargo xtask verify` and `cargo xtask replay <trace>`, seeded replay, headless XDG/SHM clients and simulated display and GPU events. Run [checks by feature](README.md#build-and-check) with `cargo xtask rust`, `headless`, `input`, `workspaces`, `navigation`, `render` or `color`. CI runs the combined checks and publishes `verification-failure` on failure.
- **S00.4** Added per-pad acceleration for timestamped raw motion. The filter preserves fractional deltas, defaults to speed `0.1` and resets its velocity estimate after idle or recalibration.
