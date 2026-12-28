# Feature ideas from Smithay compositors

**Design addendum · 25 December 2026**  
Reviewed all 17 projects in [Smithay’s README](https://github.com/Smithay/smithay) against the 155 decisions in the existing Wayland feature plan. Sixteen yielded usable references. Sudbury’s implementation could not be verified. This review covers documentation, configuration examples and selected source files. It includes no hardware or runtime results.

**First priority — make rearrangement reversible.** A user should be able to pick up a column containing an editor and a terminal, jump to another project, see exactly how it would fit and press Escape to leave both projects unchanged. The same preview mechanism can serve keyboard swaps, layout selection and three-finger moves.

## What to add first

The proposed gates match the existing plan. A proves input and graphics, B delivers the first usable desktop, C expands everyday features and D covers specialist integrations. The source column in the project survey below distinguishes upstream behavior from these proposals.

| Gate | Proposed addition | What the user gets |
|:---:|---|---|
| A | Separate content effects from monitor adjustments | A deliberate video grade survives recording. Display calibration, night tint and a temporary proofing filter stay local. |
| A | Inspect the frame under the pointer | See the surface, input target, interactive owner, logical and physical coordinates, and color conversion on the same screen. |
| B | Preview swaps and layouts | Hold a shortcut, choose using arrows and see the current windows rearrange. Release to apply once. Escape cancels. Start with scrolling and master–stack. |
| B | Carry a window to a bookmark | During a compositor move, press a bookmark key to jump straight to a saved workspace and column. Drop to commit. |
| B | Isolate fullscreen on one monitor | Optionally open a temporary workspace on that output. Exit restores the column, scroll position and focus. Other outputs stay put. |
| C | Detach a column as a group | Float, resize, move and reinsert a whole stack, preserving tabs, proportions and selected child. |
| C | Pin a live region | Select the last few lines of a build log or a video viewport. Keep it visible on another workspace without moving keyboard focus. |
| C | Park a project | Close opted-in applications, keep their slots and relaunch on demand. One shared app gets one launch across all tags. |
| C | Save a rule from the current window | Choose which properties to remember, preview the match set and export a TOML or Home Manager fragment. |
| D | Accept external layout providers | Prototype a layout in Rust outside the compositor. Preserve user resizes when the provider updates its tree. |

## Interaction and rendering contracts

### Move, preview, commit

- **Keep application drags intact.** [Libinput three-finger drag](https://wayland.freedesktop.org/libinput/doc/latest/drag-3fg.html) supplies ordinary button events. Enable bookmark jumps only after the compositor owns a window move, such as Mod plus primary drag. File drags, browser tabs and text selection remain with their current owner. Four fingers retain navigation.
- **Remember a place.** Store a stable workspace ID, column anchor and scroll offset. A missing column falls back to the workspace’s insertion point. If the workspace disappeared, show the destination picker. Never silently redirect a bookmark to a reused workspace number.
- **Preview with the latest available buffers.** Keep the proposed placement edits separate from committed state. Preserve aspect ratios, label approximate fits and avoid sending client resize requests as the user explores. Apply privacy filtering before drawing thumbnails.
- **Commit once.** Finish a keyboard preview on modifier release and a pointer move on logical button release. Revalidate affected IDs and ownership first. Cancel a stale move, including when an output vanishes. Escape discards only the preview, preserving unrelated client changes.
- **Define group membership locally.** Reordering or floating a column changes this workspace’s placements. For cross-workspace drops, show which home windows will move and which references already exist there. Deduplicate by window ID. Require an explicit share action to add tags. Keep blocked parents and modal children together.

### One window, multiple visible uses

A **live crop** is a read-only view of the source surface. Store the crop in source-local coordinates and clip it after resize. A dedicated shortcut returns to the interactive placement. The crop cannot take text focus or negotiate a second client size. Give visible crops a bounded refresh budget, clear them on source loss or lock, and apply the source’s capture policy everywhere.

A **parked slot** holds a trusted launch target and layout metadata. Ask the app to close normally and keep it live if it refuses or prompts to save. Persist a single launch record with all home and tagged positions. Match the returning main window by activation token. If assignment is ambiguous, let the user choose. Restoring document contents depends on the application.

### HDR, effects and hardware planes

| Decision | Proposed behavior | Acceptance check |
|---|---|---|
| Effect scope | Classify a custom effect as content or display-only. Require a declared color space and range for a 3D lookup table. Keep mandatory output conversion under compositor control. | With a fixed scene, switching the display profile leaves SDR capture unchanged. A content grade changes both the permitted capture and the monitor image. |
| Observe before enabling scanout | During C, test candidate plane combinations with atomic `TEST_ONLY` while continuing to composite. Record the rejection reason and retest when the output configuration changes. | A rejected candidate causes zero visible changes. Compare actual output against a composited reference separately before enabling the path. |
| Preserve overlays when possible | Wait for a stable fullscreen candidate. Allow an overlay such as a volume indicator only when blending, color, synchronization and stacking are equivalent. Immediately resume composition when any condition fails. | Show an SDR volume overlay over PQ video. Check reference white and translucent edges. Keep capture, live crops and backdrop blur on the composited path initially. |

## Survey of all 17 projects

Read in Smithay README order. A link to code identifies the implementation or example examined. A link to a guide records the behavior its authors describe. Gate letters are recommendations for this compositor.

| Project | Evidence from the project | Additional ideas for our compositor |
|---|---|---|
| 01 · COSMIC | [Swap mode](https://blog.system76.com/blog/post/cosmic-september-new-window-swapping-mode) carries a thumbnail between targets. Its [shell](https://github.com/pop-os/cosmic-comp/blob/master/src/shell/mod.rs) redirects focus to the deepest modal dialog. | **B** Give a blocked parent a visible link to its dialog. Follow that dialog when navigating between tagged placements. |
| 02 · Catacomb | The [IPC definitions](https://github.com/catacombing/catacomb/blob/master/catacomb_ipc/src/lib.rs) support app-specific scale arithmetic and gesture start and end zones. | **C** Allow a per-app scale multiplier relative to the active monitor. Verify popup positions and hit testing at fractional scales. Limit gesture overrides to unreserved gestures. |
| 03 · emskin | [Mirroring, rulers and clickable wireframes](https://github.com/emskin/emskin) make embedded window geometry visible. | **A/C** Add an inspector that can jump from a preview to its owner. Show buffer coordinates and pre- and post-transform color values for a selected permitted pixel. |
| 04 · MagmaWM | [Rust configuration code](https://github.com/MagmaWM/MagmaWM/blob/e00b16876b71e127f799a7c58dcbf5746905bfdb/src/config/mod.rs) generates a starter RON file from typed values and bindings. | **B** Generate example TOML and Nix defaults from the same schema. Round-trip both through validation in CI. |
| 05 · niri | [Overview typing](https://niri-wm.github.io/niri/Configuration:-Layer-Rules.html) focuses an external launcher. [Panel cycling](https://niri-wm.github.io/niri/Accessibility.html) returns focus to applications. Both are marked for the next release in the reviewed docs. | **C** Provide separate search and jump-label modes. An explicit search shortcut gives the launcher keyboard focus before Japanese or Chinese IME composition begins. |
| 06 · Strata | Its [sample Lua config](https://github.com/StrataWM/strata/blob/5daa4f102a7a03bb73dbe84e43d7ae1cb64d2c54/strata.default.lua) shows a runtime border toggle, generated bindings and pre-open rules. | **C** Let an IPC action apply a temporary configuration patch with a visible diff and a reset action. Keep initial placement rules synchronous and local. |
| 07 · Pinnacle | [Tree identity](https://pinnacle-comp.github.io/pinnacle/configuration/layout) preserves resize history. [Traversal overrides](https://pinnacle-comp.github.io/pinnacle/configuration/layout/custom-layouts) separate insertion order from screen position. A [Rust API](https://github.com/pinnacle-comp/pinnacle/blob/main/api/rust/src/layout.rs) returns trees. | **C/D** Alternate new terminals between two stacks without changing visual order. Key saved ratios by workspace, layout and stable node ID. Reject stale or incomplete replies and fall back to a built-in layout. |
| 08 · Sudbury | Smithay lists a ChromeOS compositor. Its linked GitLab source was inaccessible, and the [ChromiumOS repository](https://chromium.googlesource.com/chromiumos/platform/sudbury/) contains only an empty initial commit. | **Unverified.** No feature attributed. |
| 09 · wprs | [Remote applications and reconnection](https://github.com/wayland-transpositor/wprs) allow a remote session to survive a local disconnect. | **D** Group remote applications under a project tag. Keep disconnected slots available for reconnection through wprs. Distinguish reconnect from launching a fresh app. |
| 10 · Local Desktop | [External-display mode](https://localdesktop.github.io/blog/2026/10/31/external-display-trackpad/) turns the phone into a trackpad. The [Android code](https://github.com/localdesktop/localdesktop.github.io/blob/main/src/android/desktop/mod.rs) handles role changes. | **D** Let a secondary touchscreen control a different display. Restore ordinary touch on unplug and release all held inputs. See also [Denial’s input deck](https://github.com/denialwm/denial/blob/main/docs/INPUT_DECK.md). |
| 11 · Otto | [Temporary fullscreen workspaces](https://nongio.github.io/otto/workspaces/) and [stable plane promotion](https://nongio.github.io/otto/developer/drm_plane/) keep changes local to each output. | **B/C** Preserve the underlying tagged layout on fullscreen entry. Keep the temporary workspace out of saved subscriptions and numbering. Test repeated overlays for flicker. |
| 12 · DriftWM | [Drag through a bookmark](https://github.com/malbiruk/driftwm/blob/main/docs/navigation.md), [snap groups](https://github.com/malbiruk/driftwm/blob/main/docs/snapping.md) and [movable relaunch slots](https://github.com/malbiruk/driftwm/blob/main/docs/suspend.md) all preserve spatial relationships. | **B/C** Give floating neighbors a shared resize edge. Use a larger distance to break the snap than to join it. Reuse group movement for detached columns. |
| 13 · Denial | [Color and recovery controls](https://github.com/denialwm/denial/blob/main/docs/DENIALCTL.md) separate app and desktop lookup tables and can replace a hung shell. Its [plane probe](https://github.com/denialwm/denial/blob/main/compositor/src/bin/deniald/output_scheduler/plane_probe.rs) tests candidate arrangements while composing. | **A/C** Label the capture scope of every effect. Provide a recovery shortcut for restarting the bar, launcher and notification clients while keeping windows and output ownership intact. |
| 14 · Slipstream | [Gravity](https://github.com/peterwalker78/slipstream-desktop/blob/main/guide/features.md) previews layouts using current windows. [Notifications](https://github.com/peterwalker78/slipstream-desktop) can wait for a pause in typing, with urgent delivery and a time bound. | **B/C** Share the preview mechanism across swaps and layout changes. Optionally send an opt-in notification daemon a coarse busy/idle signal without key contents. |
| 15 · xfwl4 | [4.21.4 release history](https://github.com/xfce-mirror/xfwl4/blob/xfwl4-4.21.4/NEWS) describes unified painting and hit testing, a stacking test client and independent fullscreen restoration. | **B** Derive both draw and input order from one scene snapshot. Test dialogs over fullscreen, click-through regions, animated groups and lock overlays. |
| 16 · swayward | [Container focus](https://github.com/swayward-wm/swayward/wiki/Tree-School:-Focus-the-Container) lets a subtree float intact. [Commands](https://github.com/swayward-wm/swayward/wiki/Tree-Command-Reference) resize it as a group. [Testing](https://github.com/swayward-wm/swayward/wiki/Testing-and-Conformance) covers randomized layout and IPC operations. | **B/C** Distinguish the group selected for a command from the client holding keyboard focus. Replay generated operations against an independent model of tag membership and ownership. |
| 17 · Reprise | Its [feature guide](https://github.com/reprise-project/reprise-desktop/blob/main/docs/features.md) includes live Mini View, rules generated from geometry, empty-zone suggestions and undo for untouched arrangements. | **C** Suggest windows for empty slots after a split. Offer a one-step undo while affected placements remain unchanged. Export rules as reviewable snippets for declarative setups. |

## First validation runs

[Anvil](https://github.com/Smithay/smithay/blob/master/anvil/README.md) is Smithay’s separate example. Borrow its distinction between nested and native runs, including separate switches for 10-bit output and direct scanout.

1. **Nested desktop.** Display one editor on two tagged workspaces. Preview a column swap, close an unrelated app and cancel. The editor keeps its original owner and geometry. The closed app stays closed.
2. **Physical touchpad.** Select text, drag a file, reorder a browser tab, then move a window through a bookmark. Verify balanced button events and exactly one home change in the final case.
3. **HDR and SDR monitors.** Run PQ video beside an SDR editor with an SDR recording. Toggle a content effect, display adjustment and volume overlay independently. Check captured pixels, physical output and the reported plane decision.
4. **Session recovery.** Park one app shared across three workspaces. Trigger two restores before the first window maps. Require one launch, three placements and one interactive owner. Repeat with an application that declines to close.

The recommended first demonstration combines the first two runs. It exercises scrolling, tags, reversible edits and native drag together. HDR validation proceeds independently from gate A.
