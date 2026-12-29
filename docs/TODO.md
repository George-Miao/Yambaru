# Yambaru delivery checklist

The [handoff](HANDOFF.md) defines the requirements and test fixtures. The [changelog](../CHANGELOG.md) records what landed under the same item IDs. Check an item after review, integration and its checks. Keep the stage exit open until its evidence is available, including any required hardware runs.

**In progress: S07.3.** Support startup rotation per connector. Keep the physical timing, logical layout, pointer, lock surface and upright screenshots in agreement across VT return and hotplug.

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

**Native display and trackpad** | VM, Framework scanout and Framework desktop trials passed. Physical gestures pending. | Display, Session, Test infrastructure

- [x] **S02.1** Acquire the seat and present SDR on VKMS and DRM. Handle suspend, unplug, zero outputs, resume and replug.
- [x] **S02.2** Enable native three-finger drag per pad and route grabs, moves and serial-validated URI transfers through normal pointer input.
- [x] **S02.3** Deliver the first fast drag frame, preserve tap and recontact semantics, reserve four fingers and balance buttons on interruption.
- [x] **S02.4** Calibrate both axes from X resolution, filter pointing and dragging before clipping, and report calibration fallback.
- [ ] **Exit** On a physical internal pad with tapping enabled, verify that a fast three-finger drag delivers its first motion in the press frame. With tapping both on and off, check fine pointing and dragging from rest, selection, tab and title-bar moves, Mod-drag and cross-app file drops. Require continuous motion, balanced buttons and no unintended workspace switches.

`cargo xtask verify S02` ran the compositor as an unprivileged tty user on Linux 6.18.68 with VKMS at 1280x720, 60 Hz and scale 1. The guest observed 72 gain applications for 72 pad motions, seven balanced presses and releases, two text selections and one URI transfer. Removing the pad during another drag canceled it without a drop. Reload deferred changes during a grab. Output replug and VT resume presented fresh frames.

With motion pending, the patched library sent the press and movement in the same input frame that started a stock swipe. On fresh contact, libinput reset motion history and movement began on the next eligible sample. Tap-off and external-pad controls matched stock. The guest did not test a physical drop or four-finger navigation.

The [optional native smoke test](../README.md#optional-native-smoke-test-linux) repeats the display and profile checks on Linux in a spare login. On the Framework, use `arm --desktop --require-pad` for the workspace trial, then `yambaru-native-smoke desktop-verify` from the original desktop. A basic or older runner refuses this request without switching VTs. Only the operator can select desktop mode when arming. Machines without a pad can omit `--require-pad`.

For basic scanout, use `arm --require-pad`. In either mode, `run` requests one trial and `verify` requests two without requiring desktop mode. Trials run without sudo after arming. Each has a 45-second limit. A successful pair returns to the original desktop twice and leaves the same runner armed. There is no idle timeout.

The guest checks that a basic runner refuses `desktop-verify` without leaving the original login. In desktop mode it checks two trials with a focused `foot` window on a confirmed workspace across reloads. Require one `PASS desktop:` line in each report.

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

**Window membership and placement** | Available in the opt-in [desktop](../README.md#desktop-quickstart). [Gate A](#s04) remains open. | Policy

- [x] **S05.1** Combine homes and tags without duplicates. Preserve placements, empty tails and output affinity across hotplug.
- [x] **S05.2** Assign one visible controller, fit previews and defer transfers during grabs.
- [x] **S05.3** Solve scrolling and master-stack layouts with stable geometry, shared edges, floating and fullscreen states.
- [x] **S05.4** Separate requested and committed geometry. Hit-test presented content through delayed commits and scrolling.
- [ ] **Exit** After gate A, repeat the set-model and mixed-scale checks on the integrated desktop build.

`nix develop -c cargo xtask workspaces` runs without a physical display or KVM. A 768-action replay checks membership, focus and ownership against an independent set model. Real XDG clients on private 100% and 150% outputs keep the last buffer visible through a delayed commit and transfer control from A to B and back. Removing a tag or unplugging the owner changes the input target without delivering an unmatched release.

The headless checks compare displayed pixels and pointer coordinates after panning, cropping, changing scale or rotating a retained buffer. They also check popup visibility, floating and fullscreen restoration, and that a resize on one output cannot postpone another output's expired frame.

**S05.3** Super+M maximizes the focused window in the work area. Super+F toggles fullscreen on its controlling display. Leaving fullscreen restores the previous state, including maximized. Windows that open behind it cannot take focus or block the restore shortcut. The private desktop checks match XDG state to its configure serial and check displayed pixels, not just requested sizes.

Super+Shift+Space switches the focused window between floating and tiled. Its place in both layouts and its last floating bounds stay with that placement. Checks cover changing the work area, panning away, client size limits and dragging a corner before retiling.

## S06

**Navigation, input and animation** | Navigation and window styling available with `--native --desktop`. The private input method and window hooks remain test-only. | Session, Policy, Graphics

- [x] **S06.1** Pan or switch with four fingers. Open overview with an inward pinch or Super+O, browse with two fingers and confirm with Enter or a click. Escape cancels. Three fingers remain available for drag.
- [x] **S06.2** Show workspaces, tags, control and attention. Focus or reveal a neighbor, respect popup and modal grabs, and move, share, resize or pan with drag guides, edge scrolling and cancellation.
- [x] **S06.3** Remember XKB layouts globally or per window. Set repeat and shortcut cooldowns, respect shortcut inhibition and pair releases across reload and unplug. Apply typing suppression, natural scroll and handedness. Handle lid and tablet switches. Keep input method popups with the active editor.
- [x] **S06.4** Use the displayed window shape for painting and pointer input. Draw rounded corners, focus rings, shadows and opacity. Set transition timings or use reduced motion. Keep the last working effect when a replacement fails.
- [x] **Exit** The integrated navigation checks passed mixed-scale transfers, cancelled gestures, modal grabs, IME focus, held keys across reload and unplug. In `yambaru-navigation-vm`, the completed four-finger swipe switched workspaces once. The cancelled swipe and three-finger file drag did not switch. This software result does not replace the [physical pad checks](#s02) or [Gate A](#s04).

**S06.4** After unplug during a resize, the surviving display needs no extra animation frames. The headless check verifies that advancing animation time leaves only the withdrawn display's five-second Wayland cleanup timer, with its original deadline.

`nix develop -c cargo xtask navigation` runs real Wayland clients on private 100% and 150% outputs. The checks follow displayed pixels and input through axis lock, cancellation, overview, focus changes and unplug. A live preview can display a new buffer without taking control or receiving a frame callback.

The placement checks compare drag guides with the final window size and position. Only the initiating button completes a drop. Escape cancels the drag, including edge scrolling. A move changes home. A Share drop adds the displayed tag without moving home. The checks cover narrow tag lists, client size limits and unplug during a focus change.

**S06.2** Super+Shift+Page Up or Page Down moves the focused window's home to the adjacent workspace on its output and follows it. The order does not wrap. Tags stay attached. Keyboard and drag moves leave the window in place if another maximized or fullscreen window would hide it. Headless clients check key delivery after moving to a new workspace and back, including when a non-modal dialog is open.

The same private clients verify that a popup keeps input when a modal dialog opens. Closing the popup or clicking outside transfers focus directly to the dialog without sending the dismissal click to another window. A live application can request attention without taking focus. A request from a withdrawn window does neither.

The keyboard checks switch between US and German layouts, reload with AltGr latched and recover inhibited shortcuts with Super+Escape. Private clients compose Japanese text. Input method popups move to the controlling output above the workspace labels, then disappear on blur. A late frame cannot restore a detached popup. Edits for the previous editor never reach the new one.

**S06.3** Bind `move-to-previous-workspace` and `move-to-next-workspace` to a press, not a repeat or release. `yambaru-desktop-vm` checks home, focus and key delivery after moves in both directions. It also checks that a custom move shortcut and built-in navigation still work after a conflicting reload is rejected.

`toggle-floating`, `toggle-maximized` and `toggle-fullscreen` also require a fresh key press. `yambaru-desktop-vm` checks completed frames, client state and key delivery through maximize, fullscreen and restore to both floating and tiled layouts.

`nix build -L .#checks.x86_64-linux.yambaru-navigation-vm` uses a virtual touchpad and confirmed VKMS frames. Canceling a swipe kept the original workspace. Lifting after a second swipe switched once. A three-finger drag transferred one file URI without another switch. Both client pairs received two-finger pinches, but not the four-finger gestures or Escape used to close overview. These are guest results, not [physical touchpad qualification](#s02).

`nix build -L .#checks.x86_64-linux.yambaru-devices-vm` checks [input settings](../README.md#input-settings-in-the-devices-guest) on Linux. With typing suppression enabled, typing on the internal keyboard stopped touchpad motion. Typing on USB did not. The guest verified button reversal, wheel direction across reload, lid and tablet changes, and external input during tablet mode. Switching tablet mode off restored the internal keyboard and touchpad. Removing the active switch instead restored the pad. In that case the guest verified the keyboard after reconnecting it, not automatic keyboard recovery.

With one or two keyboards holding the same shortcut, unplugging its original keyboard canceled the action and balanced the keys sent to the client. A normal release switched layouts while idle and before a following key in the same report. The check waits for `yam snapshot` to show fewer keyboard sources and `settled: true`, then checks the client's event order. This tests disconnects visible by the time the shortcut runs. Linux can report a key release before reporting removal.

The [window scene lab](../README.md#window-scene-lab) uses the last displayed frame for clicks, even during a resize. A click through a rounded corner reached the window underneath. Menus stayed usable beyond their parent. A client that delayed a resize on one output did not stall animation on the other. The waiting output resumed on a new buffer or fitted the old one at its deadline.

`nix build -L .#checks.x86_64-linux.yambaru-color` checks the scene on software Vulkan with SDR and PQ targets. It compares partial updates around moving windows and a blurred panel with a full redraw. The tests check that effects see only the permitted backdrop and that a rejected frame cannot move the input region.

`nix build -L .#checks.x86_64-linux.yambaru-export` checks six window-effect images in a VKMS guest. A malformed shader, unsupported control flow, an invalid duration and an out-of-range background rate each left the previous effect and keyboard repeat rate intact. A valid reload changed both and applied the new [hidden-window rate](#s10). These are software results, not physical HDR qualification.

## S07

**Gate B: installable desktop** | Opt-in preview. Output is currently limited to SDR. Keep the existing login as a fallback. | Services, Integration, Session

- [x] **S07.1** Validate TOML and Nix settings, resolve includes and reload rules atomically with rollback.
- [x] **S07.2** Package the session and CLI, status reporting, Waybar, portals, NixOS and Home Manager modules.
- [ ] **S07.3** Provide panels, decorations, selection, restricted data control, output controls, idle handling and SDR screenshots.
- [ ] **S07.4** Authorize privileged protocols and keep all outputs covered through hotplug and locker failure.
- [ ] **Exit** Exercise login, rollback, reload under grab, slow subscribers, lock and recovery, hotplug and resume. Run the native demo.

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

**S07.2** `nix build -L .#checks.x86_64-linux.yambaru-desktop-vm` exercises the normal package on VKMS as a regular user. It checks that a startup terminal opens once across VT changes and hotplug, a rejected reload keeps the working shortcut, and a failed launch doesn't prevent the next one. It also exercises navigation, three-finger drag and clean exit with a live terminal.

`yambaru-session` checks the opt-in NixOS entry and typed user settings. `yambaru-session-vm` starts the installed entry as a regular user with and without a profile. Neither check activates Home Manager or changes the Framework login.

The NixOS [monitor sharing option](../README.md#optional-monitor-sharing) selects a separate package and a ScreenCast backend for Yambaru. It requires D-Bus, desktop portals, WirePlumber and a PipeWire server running version 1.6 or later. The session profile must opt in separately and keep a stop shortcut available in every keyboard layout.

[Desktop status](../README.md#desktop-status-and-waybar) separates the ordered workspace list from what each output actually displayed. `yam desktop --watch` sends complete snapshots, so a slow reader can skip intermediate revisions. `yam waybar` formats the confirmed view for a custom module.

[Standard workspace lists](../README.md#standard-workspace-lists) give trusted shell clients one read-only `ext-workspace-v1` group per output. The active flag uses the same presentation evidence as `yam desktop`. Workspace numbers follow list order and are not permanent identities.

`cargo xtask layer` checked late output binds, migration and return of a workspace on unplug and replug, urgency, child destruction and revocation on lock. In `yambaru-shell-vm`, Waybar received both active flag changes together on each switch to the empty workspace and back. Its custom `yam waybar` module still followed the layout. This completes the controls item, not the physical Gate B checks.

[Gesture and grab diagnostics](../README.md#gesture-and-grab-diagnostics) are available in explicit native snapshots. A gesture's route stays with its original finger count. The pointer owner can change during a press, for example when a file drag starts. Neither field identifies the receiving window.

`yambaru-vm` checked the handoff from a press to a file drag and the end of the grab. `yambaru-navigation-vm` compared a client pinch and active, cancelled and completed workspace swipes with the reported routes. `yambaru-lock-vm` checked that a gesture observed before manual lock disappeared on lock and stayed absent after authenticated unlock. These use virtual input, not the Framework touchpad.

**S07.3** `nix develop -c cargo xtask desktop` exercises clipboard and primary selection between Wayland clients, loss of focus, and negotiation of client-side decorations. Ordinary clients cannot use background data control.

The [optional clipboard manager](../README.md#optional-clipboard-manager) gets its own login connection. `cargo xtask desktop` checked both directions on both selections, stale offers, single-use sources, lock, loss and return of the last display, and manager exit. The layer, lock and cast checks passed without exposing data control to those clients. `yambaru-desktop-vm` compared the private and public registries, rejected a permission change on reload and counted one launch across VT changes and hotplug. The module, shell and lock checks passed too.

With no manager configured, `yambaru-apps-vm` waited for Firefox to confirm the full text selection on a local page and checked the exact UTF-8 text pasted into foot on another workspace. Firefox regained keyboard focus on its original workspace when foot closed. Both status feeds followed the switch back and the removal of each workspace as its last window closed.

[Trusted panels and notifications](../README.md#trusted-panels-and-notifications) are opt-in. `cargo xtask layer` checks reserved space, popup grabs, keyboard handoff and lock isolation. A click on a panel must not select an overview card underneath it. A menu dismissed while locked must not reappear on unlock. `yambaru-shell-vm` runs Waybar and mako, changes the layout, dismisses a notification by clicking it and checks that foot regains its space when the panel closes.

**S07.3** Fullscreen hides ordinary top panels and idle labels on the controlling output. Overlay notifications and panels with exclusive keyboard access remain available. The headless checks cover a resize on another output and a fullscreen window with no drawable pixels. `yambaru-color` checks that a hidden panel's new buffer is presented only after a successful restore, even if the first display update fails. In `yambaru-shell-vm`, the pointer switches from Waybar to foot in fullscreen and back to the same panel on restore. A mako notification on Overlay stays clickable.

[Display timing](../README.md#display-timing) is a startup setting, not a live mode switch. In `yambaru-session-vm` the generated 60001 mHz request fell back to 60000 mHz. A 1920x1080 mode at 60 Hz survived a rejected reload, unplug and VT return. The same terminal retained focus and its output capture was 1920x1080. KMS tests covered rejected submissions, fallback failure and device loss. The native input, desktop, lock, multihead and export guests passed. Check the Framework panel separately.

[Locked display standby](../README.md#locked-display-standby) is opt-in, independent of idle locking and reloadable. In the installed VKMS guests the display controller stopped scanning out without losing its mode or output identity. Keyboard and pointer wake restored the same locker. The desktop, session, multihead and export checks passed. This is display power management, not system suspend.

`cargo xtask idle` exercises idle notification and inhibition. An inhibitor must belong to visible content to postpone the optional idle lock.

[Presentation mode](../README.md#presentation-mode) is an explicit exception to automatic locking, with no default shortcut. `cargo xtask idle` checked two displays, the independent lifetime of an app's inhibitor, reload and loss of the last display. The Vulkan tests saw the reminder outside fullscreen but not in the screenshot. In `yambaru-lock-vm`, manual lock cleared the pause on both status feeds. PAM restored the application and the next idle lock still fired. The session, desktop, color, shell, sleep hook and sharing checks passed.

[Desktop screenshots](../README.md#desktop-screenshots) use Super+Shift+P (`screenshot-output`) for the active output and Super+Ctrl+P (`screenshot-window`) for the visible body of the focused window. Super+P (`screenshot`) lets you drag a region, click an outlined window or press Enter for the output under the pointer. C toggles the crosshair. The private PNG is temporary.

`yambaru-desktop-vm` decoded two mode-0600 sRGB PNGs of the same terminal. After a privacy reload only the opaque mask remained. Pixman and `yambaru-color` checked permitted pixels, cursor exclusion and refusal to publish after lock. The software fixture also covered replacing the output and restoring a previous privacy policy during encoding. `yambaru-session`, `yambaru-export` and `yambaru-cast-vm` passed with the shortcut installed.

For a window capture, both renderers excluded a second visible app behind rounded corners and translucent pixels. Pixman also checked 150% scale, denied a protected target and cancelled a pending save when the window moved. `yambaru-desktop-vm` matched the PNG to the floating client's dimensions and pixels before and after fullscreen. `yambaru-session` checked the remapped action.

The picker waits for its prompt to appear and keeps input away from apps until the prompt disappears. Pixman checked a click on the unfocused window, switching displays, reverse drags, clipping at 150%, cancelled input, lock and unplug. `yambaru-color` rejected a failed presentation and checked that the outline and instructions stayed out of the PNG pixels. `yambaru-desktop-vm` checked Escape, cursor inclusion, exact drag dimensions and delivery of the next ordinary keystroke. The installed session, lock and cast checks also passed. No physical display was used.

**S07.4** The VKMS fixture checks both sides of the idle-lock deadline with an isolated runtime. If a lock becomes due during a settings reload, the lock wins and the previous privacy policy remains in force. The check also runs without a login session.

**S07.4** The [session lock](../README.md#session-lock) needs a working swaylock PAM service. `cargo xtask lock` checks private locker admission, opaque coverage and input isolation. An ordinary application must stay connected when it processes a display announcement after a quick unplug and replug under lock. While locked, only a confirmed lock surface can receive keys. A black screen is not evidence that authentication is ready. While locked, both live status feeds must clear. Recovery must show the current workspace, not the view cached before locking. After a display reconnects, unlock and type without clicking. The same window must receive the input if it is still in control. Closing it while locked must not send keys to its neighbor.

`yambaru-lock-vm` exercises manual and idle locking, loss and return of a display, locker replacement and authenticated unlock in a disposable login. Check lock coverage and recovery on the physical Framework before relying on it. Do not assume suspend triggers locking.

**S07.4** `yambaru-lock-vm` unplugged a sleeping display and waited for a freshly covered replacement. A printable wake key did not enter the next successful PAM request. Both status feeds stayed redacted. `yambaru-sleep-vm` confirmed a second `yam lock` while the display was dark. The Vulkan fixture rejected a wake frame and verified that keyboard focus waited for the successful retry. These checks do not establish physical wake reliability.

[`yam lock`](../README.md#lock-command-and-optional-sleep-hook) waits for an opaque cover on every current display. Before relying on the optional hook, check that logind granted swayidle a sleep delay inhibitor. `yambaru-sleep-vm` checks this grant, a logind lock request and a second command while locked. It does not put the machine to sleep. A failed hook or an expired delay can leave a laptop unlocked on resume.

## S08

**Extended layouts and workflows** | Needs gate B, parallel with S09 | Policy, Session

- [ ] **S08.1** Add strips, tabs, grids, monocle, recursive splits and height presets with stable restoration.
- [ ] **S08.2** Add simulated fullscreen, minimize, sticky and always-on-top states and scratchpads with failed-launch recovery.
- [ ] **S08.3** Add jump labels, scoped switching, hot corners, shortcut help, accessibility, modes, touch and pickers.
- [ ] **Exit** Round-trip layouts under client churn. Exercise launch failures, rapid toggles, keyboard access and privacy changes during transitions.

## S09

**Compatibility and authorized sharing** | Opt-in SDR compatibility preview. Gate B remains open. | Compatibility, Services

- [ ] **S09.1** Associate rootless X11 surfaces in either order and preserve menu stacking, focus, selection, drag and privacy policy.
- [ ] **S09.2** Bind SDR PipeWire streams to grants with bounded buffers, indicators, source switching and immediate revocation.
- [ ] **S09.3** Authorize virtual devices and shortcuts separately, restrict targets and release held inputs on loss of access.
- [ ] **Exit** Test XWayland association, mixed scales and restart, then share, switch and revoke a tagged window through OBS or a browser.

**S09.1** The [optional X11 bridge](../README.md#optional-x11-applications) starts on demand for ordinary desktop applications. `yambaru-x11-vm` exercises native and X11 applications at 150%, selection transfer and bridge restart in a disposable login. This does not qualify mixed-scale displays, both association orders, menus or drag and drop.

**S09.2** [Monitor sharing](../README.md#optional-monitor-sharing) requires approval for each new stream. `cargo xtask cast` checks client isolation and protected content. `yambaru-cast-vm` exercises cancellation, approval, PipeWire video, pause and resume on the same connection, disconnect, manual stop and locking in a disposable login.

Changing which applications are protected cancels both pending prompts and active streams. Check that the next share needs fresh approval and uses the new policy. Reordering the same IDs or repeating them must not interrupt a stream. Window selection, switching sources within a stream and the tagged-window demo remain open.

## S10

**Gate C: performance and gaming** | Profiling starts in S03. Final qualification needs S08 and S09. | Display, Graphics

- [ ] **S10.1** From S03, trace median and p99 input latency, CPU preparation, Vulkan recording and submission, GPU time and missed deadlines per output. Bound background frame rates. Repeat the scrolling, SDR capture and slow-subscriber workload on mixed-refresh HDR and SDR hardware. Trial a render thread only if traces justify it.
- [ ] **S10.2** Qualify direct scanout against composition. Add opt-in VRR, temperature controls and escapable pointer confinement.
- [ ] **Exit** Attach timing distributions and the thread decision. Verify independent refresh, equivalent output, immediate fallback and safe retirement.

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

## S11

**Gate D: specialist features** | Needs gate C | Qualify each item independently

- [ ] **S11.1** Policy: restore focus, slots and layouts across deck mode, grouped outputs, tiled scratch space and terminal replacement.
- [ ] **S11.2** Session: verify magnification and tablet mappings across zoom, rotation, scaling and output removal.
- [ ] **S11.3** Graphics: validate ICC transforms, independent mirrors and private virtual displays per target.
- [ ] **S11.4** Display: exercise multi-GPU import or copy, asynchronous flips, DRM leases, revocation and session recovery.
- [ ] **Exit** Enable only tested device combinations, each with a verified fallback.

L01-L15 remain deferred. The two inventory rows marked X are excluded.
