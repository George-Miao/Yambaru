# Wayland compositor feature plan

**25 December 2026 · 155 baseline decisions across 12 categories · 15 [later goals](#later-goals)**

The gate marks where work on a feature starts. Several rows describe the same subsystem. Counts measure coverage of the comparison. Implementation effort varies by feature. This is a proposal for a new compositor.

| Gate | Rows | Purpose |
|:---:|---:|---|
| A | 18 | Prove native input, mixed HDR and SDR, custom effects and presentation. |
| B | 82 | Build the first usable scrolling desktop and multi-workspace workflow. |
| C | 41 | Expand everyday use, rules, app compatibility, sharing and performance. |
| D | 12 | Add specialist features after the baseline has passed its tests. |
| X | 2 | Leave out of the initial scope. Reconsider with a concrete use case. |

**Prior art.** M links to a Mango reference and N to a niri reference from the original comparison. Links point to related manuals, source files, discussions or proposals. The proposals may extend or change the behavior of both projects.

**Key differences in this design.** The window has one home and a placement in each matching workspace. Only one placement supplies interactive client geometry. Native drag and four-finger navigation use separate input paths. HDR, effects and capture share a renderer with distinct destination policies.

## 1. Layout and sizing

| Feature | Gate | Proposed behavior | Prior art |
|---|:---:|---|---|
| Tiling models | B | Store a layout per workspace. Preserve each layout’s ordering and size settings when switching. | [M][s1] · [N][s2] |
| Horizontal scrolling | B | Open new columns beside focus, keeping existing widths steady. | [M][s1] · [N][s2] |
| Vertical scrolling layout | C | Reuse the strip layout with axes exchanged. Make gesture orientation visible. | [M][s1] · [N][s3] |
| Stacking within a strip | B | Insert or expel a window from a column without losing its remembered width. | [M][s4] · [N][s5] |
| Tabbed groups | C | Toggle a group between split and tabs. Only the selected tab accepts input. | [M][s4] · [N][s6] |
| Master and stack | B | Offer adjustable master count and ratio. Keep the previous scroller state. | [M][s1] · [N][s6] |
| Grid and fair tiling | C | Offer a balanced grid and a near-square automatic grid. Treat transpose as an option. | [M][s1] · [N][s6] |
| Deck layouts | D | Keep master windows visible while cycling a tabbed stack. | [M][s1] · [N][s6] |
| Monocle | C | Show one focused tiled group within the work area. Preserve floating overlays. | [M][s1] · [N][s7] |
| Recursive tiling | C | Add binary splits with pointer or explicit orientation, ratios and drop previews. | [M][s1] · [N][s6] |
| New tiled windows | B | Default to an adjacent column. Offer explicit insertion inside a group. | [M][s1] · [N][s2] |
| Width presets | B | Remember widths per placement, with logical-pixel and fractional presets. | [M][s1] · [N][s6] |
| Height presets | C | Remember heights per group and allow automatic redistribution. | [M][s1] · [N][s6] |
| Centering | B | Center always, only on overflow or never. Respect a separate lone-column preference. | [M][s1] · [N][s6] |
| Fit available space | B | Expand to the available work area. Restore the previous width on toggle. | [M][s1] · [N][s5] |
| Gaps and reserved space | B | Honor panel exclusive zones before applying outer gaps, inner gaps and single-window rules. | [M][s8] · [N][s6] |

## 2. Workspaces and displays

| Feature | Gate | Proposed behavior | Prior art |
|---|:---:|---|---|
| Organization | B | Use stable IDs and a dynamic vertical list on each output. Numbers are current positions. | [M][s9] · [N][s10] |
| Multi-tag membership | B | A client has one home and any number of tags. Every matching workspace gets one placement. | [M][s11] · [N][s10] |
| Combined views | B | Combine home membership with included tags by union. Deduplicate a window matching several tags. | [M][s4] · [N][s12] |
| Dynamic empty spaces | B | Keep one empty tail per output. Temporary tag matches alone do not create workspaces. | [M][s4] · [N][s10] |
| Persistent destinations | B | Names and saved tag subscriptions keep workspaces alive without home windows. | [M][s11] · [N][s13] |
| Previous view | B | Keep focus and last-workspace history by ID. Skip vanished entries. | [M][s4] · [N][s5] |
| Layout per destination | B | Choose a layout and retain a scroll anchor per workspace. Allow output-specific defaults. | [M][s11] · [N][s13] |
| Moving between outputs | B | Move a window’s home or move an entire workspace. Transferring control alone leaves home unchanged. | [M][s4] · [N][s5] |
| Synchronized switching | D | Offer explicit output groups for synchronized project changes. Keep ungrouped outputs independent. | [M][s4] · [N][s10] |
| Reordering workspaces | B | Move workspaces by index, before another ID or to an output. Retain focus. | [M][s9] · [N][s10] |
| Monitor unplug and replug | B | Restore detached workspace groups by output identity unless the user has explicitly moved them. | [M][s14] · [N][s10] |

## 3. Windows and focus

| Feature | Gate | Proposed behavior | Prior art |
|---|:---:|---|---|
| Floating windows | B | A per-workspace floating layer holds dialogs and manually floated windows. | [M][s4] · [N][s15] |
| Floating placement | B | Remember anchored logical positions. Clamp unreachable title bars after scale or monitor changes. | [M][s9] · [N][s15] |
| Maximize and fullscreen | B | Separate full-width, maximize to work area and true fullscreen over panels. | [M][s4] · [N][s16] |
| Simulated fullscreen | C | Let a client present as fullscreen inside a normal placement for games or presentations. | [M][s4] · [N][s16] |
| Minimize and restore | C | Minimize the window everywhere. Keep local reference hiding as a separate action. | [M][s4] · [N][s5] |
| Sticky windows | C | Offer an output-local sticky placement that follows workspace changes. | [M][s11] · [N][s17] |
| Overlay window state | C | Support a user-managed always-on-top layer beneath lock and privileged shell UI. | [M][s11] · [N][s17] |
| Scratchpad pool | C | Summon the most recent hidden window and cycle through the pool. | [M][s18] · [N][s5] |
| Named scratchpads | C | Name scratchpads and specify a launch command. Prevent duplicate launches during startup. | [M][s18] · [N][s19] |
| Tiled scratch workspace | D | Toggle a temporary tiled workspace over the current one with its own focus history. | [M][s18] · [N][s5] |
| Terminal swallowing | D | Allow explicit terminal-to-child replacement. Restore the original slot when the child exits. | [M][s11] · [N][s20] |
| Directional focus | B | Navigate by geometric direction, within a group, by history or by stable ID. | [M][s4] · [N][s5] |
| Move and exchange | B | Distinguish reordering a placement, swapping groups and moving a window home. | [M][s4] · [N][s5] |
| Focus policy | B | Support click focus and optional pointer focus with a scroll threshold. Preserve grabs. | [M][s9] · [N][s21] |
| Urgency | B | Expose urgency to the bar and overview without automatic focus stealing. | [M][s8] · [N][s6] |

## 4. Overview and navigation

| Feature | Gate | Proposed behavior | Prior art |
|---|:---:|---|---|
| Overview | B | Zoom out from the current arrangement. Keep normal navigation bindings useful. | [M][s22] · [N][s12] |
| Workspace previews | B | Preview nearby workspaces in order. Expose names, tags and control ownership to shell clients without overlaying window contents. | [M][s22] · [N][s12] |
| Drag between workspaces | B | Drag to move home. A separate share operation adds a tag without changing home. | [M][s22] · [N][s12] |
| Keyboard jump labels | C | Assign stable labels during an overview session. Keep labels out of text input. | [M][s22] · [N][s12] |
| Carousel | X | Omit an additional carousel. The overview and recent-window switcher cover this navigation task. | [M][s22] · [N][s23] |
| Alt-Tab switcher | C | Add a recent-window switcher with output, workspace, app and global scopes. | [M][s22] · [N][s23] |
| Hot corners | C | Make overview corners optional per output and suppress accidental activation during games. | [M][s22] · [N][s24] |
| Desktop magnification | D | Provide a magnification pass with pointer tracking. Keep the hit-test transform synchronized. | [M][s22] · [N][s25] |
| Screen reader integration | C | Announce workspace changes, focus, switcher selection and compositor dialogs through accessibility interfaces. | [M][s26] · [N][s25] |
| Shortcut help overlay | C | Generate a searchable cheat sheet from active bindings, their modes and user labels. | [M][s4] · [N][s27] |

## 5. Trackpad, touch and pointer

| Feature | Gate | Proposed behavior | Prior art |
|---|:---:|---|---|
| Three-finger window drag | A | A client title bar can initiate a normal move. Mod plus primary drag moves from content. | [M][s28] · [N][s3] |
| macOS-style three-finger drag | A | Enable native libinput drag per capable touchpad. Test text selection, tabs, file transfer and release. | [M][s29] · [N][s30] |
| Tap and drag | A | Keep tap-to-click, tap-and-drag, tap mapping and drag lock separately configurable. | [M][s31] · [N][s21] |
| Live swipe navigation | B | Four-finger swipes pan the strip or switch workspaces. A cancelled sequence restores the starting view. | [M][s31] · [N][s3] |
| Custom swipe and pinch bindings | B | Allow pinch and swipe actions per device. Reject conflicts with the reserved native drag count. | [M][s32] · [N][s3] |
| Overview touch input | B | Two fingers navigate in overview. Primary drag reorders a window. Keep a keyboard fallback. | [M][s32] · [N][s12] |
| Mouse drag gestures | B | Provide Mod plus primary, secondary and middle buttons for move, resize and pan. | [M][s32] · [N][s3] |
| Tiled window drops | B | Show insertion guides and autoscroll at edges. Escape restores the prior slot. | [M][s9] · [N][s3] |
| Double-click resize edges | C | Double-click a horizontal edge to restore height or a side edge to toggle full width. | [M][s9] · [N][s3] |
| Mouse preferences | B | Expose acceleration, handedness, scroll method, natural direction and speed. | [M][s31] · [N][s21] |
| Touchpad suppression | B | Support typing suppression, external-mouse suppression and a runtime toggle. | [M][s31] · [N][s21] |
| Per-device configuration | A | Persist requested input policy and report effective device capabilities on add, resume and reload. | [M][s31] · [N][s21] |
| Touchscreen | C | Route native touch and map devices to outputs. Offer overview touch input as a separate mode. | [M][s31] · [N][s21] |
| Drawing tablet | D | Map a drawing tablet to a fixed output, focused output or focused placement. | [M][s31] · [N][s21] |
| Cursor | A | Start with a color-managed software cursor. Add themes, hide and warp policies in B. | [M][s26] · [N][s33] |

## 6. Keyboard, shortcuts and input methods

| Feature | Gate | Proposed behavior | Prior art |
|---|:---:|---|---|
| Keyboard configuration | B | Configure XKB, repeat, options and initial lock states per keyboard class or device. | [M][s31] · [N][s21] |
| Layout switching | B | Allow global or per-window keyboard layout memory. Report the active layout to the bar. | [M][s31] · [N][s21] |
| Binding syntax | B | Bind symbolic keys or physical positions and validate conflicts before applying a configuration. | [M][s4] · [N][s27] |
| Key release | B | Pair press and release actions by input source. Resolve active bindings before changing modes. | [M][s4] · [N][s34] |
| Modes and submaps | C | Provide named modes with a set of always-available escape actions. | [M][s4] · [N][s27] |
| Multiple actions per key | C | Permit ordered batches issued against one revision. Run external processes after state publication. | [M][s4] · [N][s27] |
| Repeat and cooldown | B | Configure repeat, cooldown and one-shot actions per binding. | [M][s4] · [N][s27] |
| Pointer and scroll bindings | B | Bind extra buttons, wheel directions and scroll ticks, with per-device modifiers. | [M][s32] · [N][s27] |
| Shortcut inhibition | B | Respect application inhibition and retain an explicit escape binding. | [M][s9] · [N][s27] |
| Shortcuts while locked | B | Require lock-safe actions to be explicitly allowed. Keep generic commands disabled while locked. | [M][s4] · [N][s27] |
| Background app shortcuts | C | Support app shortcuts through a consent-based portal. Do not forward arbitrary key streams. | [M][s11] · [N][s35] |
| Lid and tablet switches | B | Handle lid, tablet mode and external output events as policy transitions. | [M][s32] · [N][s36] |
| Input methods | B | Integrate text input, popup placement and IME activation. Exercise CJK composition across focus changes. | [M][s26] · [N][s37] |

## 7. Rules and automation

| Feature | Gate | Proposed behavior | Prior art |
|---|:---:|---|---|
| Window matching | B | Match app ID, title, protocol role, parent and activation context with include and exclude clauses. | [M][s11] · [N][s20] |
| Focus and state matching | B | Expose focus, visibility, active placement, urgency and capture state to dynamic rules. | [M][s11] · [N][s20] |
| Initial placement | B | Choose home, initial tags, target output and optional group at first map. | [M][s11] · [N][s20] |
| Initial state | B | Determine float, tile, geometry, maximize, focus and startup behavior in a single pass. | [M][s11] · [N][s20] |
| Size and decoration rules | B | Reconcile app constraints and user limits. Fit temporary mismatches without input offset. | [M][s11] · [N][s20] |
| Layer-shell rules | B | Match panel namespaces, layer and output. Respect exclusive zones and popup parents. | [M][s11] · [N][s38] |
| Per-window effects | B | Select effect profiles and privacy rules independently. Privacy always takes precedence. | [M][s11] · [N][s20] |
| Per-app scroll scaling | C | Let a window override the per-device scroll multiplier within bounded limits. | [M][s31] · [N][s20] |
| Start on an empty tag | C | Launch into a new workspace using an activation token. Reclaim it on failed launch. | [M][s4] · [N][s5] |
| Activation controls | B | Route valid activation to the best visible placement. Otherwise mark the client urgent. | [M][s9] · [N][s20] |

## 8. Appearance and animation

| Feature | Gate | Proposed behavior | Prior art |
|---|:---:|---|---|
| Borders and focus | B | Draw distinct active, inactive, urgent and preview indicators, sized in logical pixels. | [M][s8] · [N][s6] |
| Gradient borders | C | Add gradient rings with configurable interpolation and a consistent reference white. | [M][s8] · [N][s6] |
| Corner radius | B | Clip the visual and interactive regions together. Keep child menus outside parent clipping when appropriate. | [M][s39] · [N][s20] |
| Shadows | B | Render shadows in linear light. Expand output damage to cover the blur radius. | [M][s39] · [N][s6] |
| Transparency and dimming | B | Adjust opacity, focus dimming and backdrop dimming in the working color space. | [M][s39] · [N][s20] |
| Background blur | A | Prove a translucent blurred element over HDR content, then optimize static wallpaper caching in B. | [M][s39] · [N][s40] |
| Client-requested blur | C | Accept application blur region requests where the effect and privacy policies allow them. | [M][s39] · [N][s40] |
| Tabs and drop indicators | B | Show insertion hints and ownership markers. Add tab counts and tab selection in C. | [M][s41] · [N][s6] |
| Wallpaper and backdrop | B | Accept layer-shell wallpaper clients with a solid fallback on each output. | [M][s8] · [N][s42] |
| Animation controls | B | Set timing per event, support reduced motion and keep hit testing aligned with animation. | [M][s43] · [N][s44] |
| Easing and physics | B | Use springs for settling and easing for timed transitions. Finger tracking remains direct. | [M][s43] · [N][s44] |
| Custom animation shaders | A | Validate one local WGSL effect in mixed HDR and SDR, then extend to bounded per-window hooks in B. | [M][s43] · [N][s44] |
| Screen-wide transition | C | Offer a transition between two permitted snapshots. Discard them on privacy or lock changes. | [M][s45] · [N][s27] |

## 9. Displays, color and gaming

| Feature | Gate | Proposed behavior | Prior art |
|---|:---:|---|---|
| Output matching | A | Match connectors and EDID identity to saved policy. Expose ambiguity for identical displays. | [M][s46] · [N][s42] |
| Modes and transforms | A | Select a known-good mode and refresh. Add position, rotation and mirroring transforms in B. | [M][s46] · [N][s42] |
| Fractional and mixed DPI | B | Compute layout in logical space and round shared edges once per output. Keep mixed scales independent. | [M][s46] · [N][s42] |
| GPU routing | D | Support rendering across GPUs after validating import, copy fallback and synchronization. | [M][s46] · [N][s47] |
| Variable refresh rate | C | Offer per-output adaptive refresh with an optional fullscreen condition. Explain inactive states. | [M][s46] · [N][s42] |
| Direct scanout | C | Use only when source and destination are equivalent. Fall back atomically for overlays or capture. | [M][s48] · [N][s47] |
| Tearing control | D | Gate asynchronous flips on hardware support, presentation intent and user policy. | [M][s46] · [N][s37] |
| Explicit DRM sync | A | Track each commit and all consumers. Test delayed acquisition, retirement and dropped frames. | [M][s26] · [N][s37] |
| 10-bit composition | A | Verify a Vulkan render target and atomic 10-bit scanout path. Inspect actual signal depth separately. | [M][s49] · [N][s50] |
| HDR output | A | Present PQ content beside an SDR client with custom effects. Test metadata, fallback and SDR capture. | [M][s46] · [N][s51] |
| ICC profiles | D | Add validated profiles per display and a calibrated transform path with explicit HDR policy. | [M][s46] · [N][s42] |
| Gamma control | C | Offer an SDR temperature control. Implement any HDR adjustment in calibrated linear space. | [M][s26] · [N][s37] |
| Virtual displays | D | Create a virtual output with explicit dimensions, refresh and capture permissions. | [M][s46] · [N][s52] |
| Power and output state | B | Separate sleep from removal. Revalidate modes and color descriptions after resume. | [M][s4] · [N][s5] |
| DRM leasing and VR | D | Lease only eligible non-desktop connectors. Revoke on session loss. | [M][s26] · [N][s50] |
| Offscreen games | C | Rate-limit invisible clients and allow a per-app background frame budget. | [M][s48] · [N][s53] |
| Forced cursor confinement | C | Honor requested confinement. Allow optional per-app correction with an escape binding. | [M][s11] · [N][s53] |
| Idle inhibition | B | Honor visible-surface inhibitors and expose an explicit presentation mode. | [M][s9] · [N][s37] |

## 10. X11, capture and sharing

| Feature | Gate | Proposed behavior | Prior art |
|---|:---:|---|---|
| X11 applications | C | Integrate rootless XWayland with one window identity and the same focus, drag and privacy policy. | [M][s54] · [N][s55] |
| X11 geometry and scaling | C | Expose per-output scaling and a primary output choice. Test X11 popups and game confinement. | [M][s46] · [N][s55] |
| Screenshots | B | Ship a region, output and window picker with SDR export and optional cursor. | [M][s56] · [N][s27] |
| Screen sharing | C | Provide authorized monitor streams through a portal backend and PipeWire. Use SDR by default. | [M][s57] · [N][s58] |
| Individual window sharing | C | Share the selected surface tree, respecting transient visibility, redaction and client destruction. | [M][s26] · [N][s58] |
| Live cast switching | C | Change an authorized capture source without replacing its stream. Blank on loss. | [M][s57] · [N][s58] |
| Capture privacy | A | Filter before blur, resampling, thumbnails, custom effects and color transforms. Test blocked pixel independence. | [M][s11] · [N][s20] |
| Cast indicators and events | C | Report live sources and highlight shared placements. Never expose redacted titles in public metadata. | [M][s59] · [N][s58] |
| Output mirroring | D | Mirror the logical scene to a distinct target with an independent color transform. | [M][s46] · [N][s58] |
| Screen copy APIs | C | Provide ext-image-copy-capture where supported. Apply identical access policy to any compatibility path. | [M][s26] · [N][s37] |

## 11. Configuration, IPC and integration

| Feature | Gate | Proposed behavior | Prior art |
|---|:---:|---|---|
| Implementation | A | Choose Rust, Smithay and calloop. Keep the renderer, atomic KMS adapter and policy independently testable. | [M][s60] · [N][s61] |
| Configuration | B | Use a versioned TOML schema and one canonical resolved configuration. | [M][s62] · [N][s63] |
| Includes | B | Resolve relative includes with explicit ordering, cycle errors and optional files. | [M][s62] · [N][s64] |
| Live reload | B | Validate the entire configuration, stage device changes and swap revisions without losing grabs. | [M][s9] · [N][s64] |
| Validation | B | Provide offline validation and a command to explain resolved device, output and window rules. | [M][s62] · [N][s63] |
| Startup and spawning | B | Separate login tasks, on-demand launches and reload hooks. Avoid respawning the shell on every reload. | [M][s62] · [N][s33] |
| Command line and IPC | B | Use one typed action model over a versioned Unix socket. Supply JSON and a Rust client. | [M][s65] · [N][s19] |
| Session queries | B | Query outputs, workspaces, windows, placements, effective gestures, color state and fallback reasons. | [M][s65] · [N][s5] |
| Event subscriptions | B | Send a revisioned snapshot followed by ordered changes. Resynchronize slow subscribers after a gap. | [M][s65] · [N][s19] |
| Window-specific automation | B | Address stable window and placement IDs. Reject stale or contradictory transactions. | [M][s65] · [N][s5] |
| Interactive IPC pickers | C | Provide window and color pickers. Label samples with the working space or display encoding. | [M][s65] · [N][s5] |
| Waybar integration | B | Start with a Waybar JSON subscriber for tags, focus and layouts. Retain unrelated custom modules. | [M][s66] · [N][s67] |
| Desktop services | B | Keep launcher, wallpaper, bar, notifications, lock UI and idle policy in external clients. | [M][s54] · [N][s2] |
| NixOS module | B | Provide a selectable login session, portal configuration and a typed Home Manager module. | [M][s68] · [N][s69] |
| NixOS 26.11 package | X | Use the project flake for initial packaging. Distribution-specific package versions remain external. | [M][s70] · [N][s71] |

## 12. Wayland interfaces

| Feature | Gate | Proposed behavior | Prior art |
|---|:---:|---|---|
| Desktop surfaces | A | Prove XDG shell and shared-memory and DMA-BUF clients. Add layer-shell, decorations and activation in B. | [M][s26] · [N][s37] |
| Workspace and window lists | B | Publish real workspace and toplevel identities. Keep tag projections in the compositor IPC extension. | [M][s26] · [N][s37] |
| Output control | B | Support tested mode changes, output power management and rollback on failure. | [M][s26] · [N][s37] |
| Pointer and tablet | A | Provide ordinary pointer, relative motion and grab behavior. Extend tablet support in D. | [M][s26] · [N][s37] |
| Virtual input | C | Restrict virtual input to trusted clients and user-authorized remote sessions. | [M][s26] · [N][s37] |
| Clipboard | A | Exercise real file drag-and-drop. Add clipboard, primary selection and data control in B. | [M][s26] · [N][s37] |
| Lock and idle | B | Blank every output before lock confirmation. Keep newly connected outputs locked. | [M][s26] · [N][s37] |
| Buffer presentation | A | Respect buffer synchronization, presentation feedback, damage and per-output frame pacing. | [M][s26] · [N][s37] |
| Sandbox identity | B | Filter privileged globals using trusted session context. Do not rely on a client-supplied app ID for authority. | [M][s26] · [N][s37] |

## Later goals

These 15 goals drawn from projects in [Smithay’s compositor list](https://github.com/Smithay/smithay) are deferred beyond the current milestones. This schedule supersedes the survey’s suggested gates. Promote each goal separately when its dependencies are ready.

| ID | Goal | Intended behavior | Prior art |
|---|---|---|---|
| L01 | Live layout previews | Hold a shortcut to preview layouts using current windows. Release to apply once or press Escape to cancel. Defer client resizes until commit. | [Slipstream](https://github.com/peterwalker78/slipstream-desktop/blob/main/guide/features.md) |
| L02 | Keyboard window swaps | Pick up a thumbnail, move it over a destination with the arrow keys and release to swap. Preserve keyboard focus until the swap commits. | [COSMIC](https://blog.system76.com/blog/post/cosmic-september-new-window-swapping-mode) |
| L03 | Bookmarks during a move | During a compositor-owned move, jump to a saved workspace and column, then drop to commit. Preserve ordinary three-finger text, tab and file drags. | [DriftWM](https://github.com/malbiruk/driftwm/blob/main/docs/navigation.md) |
| L04 | Detachable columns | Float, move, resize and reinsert a column as a group. Preserve tab selection, proportions and the focused child. Deduplicate shared windows at the destination. | [swayward](https://github.com/swayward-wm/swayward/wiki/Tree-School:-Focus-the-Container) |
| L05 | Fullscreen workspaces | Offer a temporary workspace on the current monitor. Exit restores the previous placement, scroll position and focus. Leave other outputs and tag subscriptions untouched. | [Otto](https://nongio.github.io/otto/workspaces/) |
| L06 | Parked applications | On request, close an app normally and retain its layout slots. Respect save prompts. Relaunch once across all tags and restore the placements when the new window appears. | [DriftWM](https://github.com/malbiruk/driftwm/blob/main/docs/suspend.md) |
| L07 | Per-app color grading | Support per-app 3D lookup tables with declared color spaces and ranges. Include content grades in permitted recordings. Keep display calibration and viewing filters local. | [Denial](https://github.com/denialwm/denial/blob/main/docs/DENIALCTL.md) |
| L08 | Hardware overlays | Keep eligible fullscreen content on its own plane under shell UI. Test candidate states while composing. Fall back immediately if color, synchronization, privacy or stacking would change. | [Otto](https://nongio.github.io/otto/developer/drm_plane/) · [Denial](https://github.com/denialwm/denial/blob/main/compositor/src/bin/deniald/output_scheduler/plane_probe.rs) |
| L09 | External Rust layouts | Send an external provider a revisioned snapshot. Retain resize history by tree and node ID. Reject stale results and use a built-in layout on timeout. | [Pinnacle](https://pinnacle-comp.github.io/pinnacle/configuration/layout) · [Rust API](https://github.com/pinnacle-comp/pinnacle/blob/main/api/rust/src/layout.rs) |
| L10 | Live miniature views | Pin a whole window or cropped region to another workspace. Preserve the interactive owner and source privacy rules. Clear the view on lock or source loss. | [Reprise](https://github.com/reprise-project/reprise-desktop/blob/main/docs/features.md) · [emskin](https://github.com/emskin/emskin) |
| L11 | Relative app scaling | Allow an app-specific multiplier relative to the active monitor. Check popups and pointer coordinates after mixed-DPI moves. | [Catacomb](https://github.com/catacombing/catacomb/blob/master/catacomb_ipc/src/lib.rs) |
| L12 | Frame inspector | Show pixel rulers, buffer and output coordinates, input target, owning placement and color values before and after conversion. Respect privacy restrictions. | [emskin](https://github.com/emskin/emskin) |
| L13 | Floating snap groups | Snap neighboring windows together. Move them jointly, resize a shared edge and pull a window free with a deliberate drag. | [DriftWM](https://github.com/malbiruk/driftwm/blob/main/docs/snapping.md) |
| L14 | Quiet typing | Let an opt-in notification daemon defer routine alerts until a pause, with a time limit and urgent bypass. Share only a busy or idle signal. | [Slipstream](https://github.com/peterwalker78/slipstream-desktop) |
| L15 | Remote applications | Integrate remote windows into project tags through wprs. Preserve their slots across disconnects and reconnect to the existing session where possible. | [wprs](https://github.com/wayland-transpositor/wprs) |

### Shared design considerations

- **Reversible layout changes (L01–L05).** Build previews against a specific layout revision. On commit, revalidate affected windows and destinations. Cancelling a preview must preserve unrelated changes.
- **Persistent placements (L06, L10, L15).** Keep layout slots independent of client lifetime. Distinguish live previews, local relaunch targets and remote sessions awaiting reconnection. Only one placement drives client size and input.
- **Effect scope (L07, L08, L10, L12).** Declare which effects apply to the content, the desktop or a specific output. Check the HDR display, SDR recording and live preview independently.

[s1]: https://github.com/mangowm/mango/blob/0.19.21/docs/window-management/layouts.md
[s2]: https://github.com/niri-wm/niri/blob/v26.04/README.md
[s3]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Gestures.md
[s4]: https://github.com/mangowm/mango/blob/0.19.21/docs/bindings/keys.md
[s5]: https://github.com/niri-wm/niri/blob/v26.04/niri-ipc/src/lib.rs
[s6]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Configuration:-Layout.md
[s7]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Tabs.md
[s8]: https://github.com/mangowm/mango/blob/0.19.21/assets/config.conf
[s9]: https://github.com/mangowm/mango/blob/0.19.21/docs/configuration/miscellaneous.md
[s10]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Workspaces.md
[s11]: https://github.com/mangowm/mango/blob/0.19.21/docs/window-management/rules.md
[s12]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Overview.md
[s13]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Configuration:-Named-Workspaces.md
[s14]: https://github.com/mangowm/mango/blob/0.19.21/src/manage/monitor.c
[s15]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Floating-Windows.md
[s16]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Fullscreen-and-Maximize.md
[s17]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/FAQ.md
[s18]: https://github.com/mangowm/mango/blob/0.19.21/docs/window-management/scratchpad.md
[s19]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/IPC.md
[s20]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Configuration:-Window-Rules.md
[s21]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Configuration:-Input.md
[s22]: https://github.com/mangowm/mango/blob/0.19.21/docs/window-management/overview.md
[s23]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Configuration:-Recent-Windows.md
[s24]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Configuration:-Gestures.md
[s25]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Accessibility.md
[s26]: https://github.com/mangowm/mango/blob/0.19.21/src/main.c
[s27]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Configuration:-Key-Bindings.md
[s28]: https://github.com/mangowm/mango/issues/745#issuecomment-5629292056
[s29]: https://github.com/mangowm/mango/blob/0.19.21/src/input/pointer.c
[s30]: https://github.com/niri-wm/niri/pull/4539
[s31]: https://github.com/mangowm/mango/blob/0.19.21/docs/configuration/input.md
[s32]: https://github.com/mangowm/mango/blob/0.19.21/docs/bindings/mouse-gestures.md
[s33]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Configuration:-Miscellaneous.md
[s34]: https://github.com/niri-wm/niri/blob/main/docs/wiki/Configuration:-Key-Bindings.md
[s35]: https://github.com/niri-wm/niri/blob/main/docs/wiki/Global-Shortcuts.md
[s36]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Configuration:-Switch-Events.md
[s37]: https://github.com/niri-wm/niri/blob/v26.04/src/niri.rs
[s38]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Configuration:-Layer-Rules.md
[s39]: https://github.com/mangowm/mango/blob/0.19.21/docs/visuals/effects.md
[s40]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Window-Effects.md
[s41]: https://github.com/mangowm/mango/blob/0.19.21/src/config/option_defs.c
[s42]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Configuration:-Outputs.md
[s43]: https://github.com/mangowm/mango/blob/0.19.21/docs/visuals/animations.md
[s44]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Configuration:-Animations.md
[s45]: https://github.com/mangowm/mango/blob/0.19.21/src/config/binding_parse.c
[s46]: https://github.com/mangowm/mango/blob/0.19.21/docs/configuration/monitors.md
[s47]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Configuration:-Debug-Options.md
[s48]: https://github.com/mangowm/mango/blob/0.19.21/docs/game-suggestion.md
[s49]: https://github.com/mangowm/mango/blob/0.19.21/src/ext-protocol/hdr.c
[s50]: https://github.com/niri-wm/niri/blob/v26.04/src/backend/tty.rs
[s51]: https://github.com/niri-wm/niri/discussions/1128
[s52]: https://github.com/niri-wm/niri/blob/v26.04/src/backend/headless.rs
[s53]: https://github.com/niri-wm/niri/blob/main/docs/wiki/Configuration:-Window-Rules.md
[s54]: https://github.com/mangowm/mango/blob/0.19.21/README.md
[s55]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Xwayland.md
[s56]: https://github.com/mangowm/mango/blob/0.19.21/docs/screenshot.md
[s57]: https://github.com/mangowm/mango/blob/0.19.21/docs/configuration/xdg-portals.md
[s58]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Screencasting.md
[s59]: https://github.com/mangowm/mango/blob/0.19.21/src/manage/misc.c
[s60]: https://github.com/mangowm/mango/blob/0.19.21/meson.build
[s61]: https://github.com/niri-wm/niri/blob/v26.04/Cargo.toml
[s62]: https://github.com/mangowm/mango/blob/0.19.21/docs/configuration/basics.md
[s63]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Configuration:-Introduction.md
[s64]: https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Configuration:-Include.md
[s65]: https://github.com/mangowm/mango/blob/0.19.21/docs/ipc.md
[s66]: https://github.com/mangowm/mango/blob/0.19.21/docs/visuals/status-bar.md
[s67]: https://github.com/Alexays/Waybar/blob/master/man/waybar-niri-workspaces.5.scd
[s68]: https://github.com/NixOS/nixpkgs/blob/nixos-26.11/nixos/modules/programs/wayland/mango.nix
[s69]: https://github.com/NixOS/nixpkgs/blob/nixos-26.11/nixos/modules/programs/wayland/niri.nix
[s70]: https://github.com/NixOS/nixpkgs/blob/nixos-26.11/pkgs/by-name/ma/mango/package.nix
[s71]: https://github.com/NixOS/nixpkgs/blob/nixos-26.11/pkgs/by-name/ni/niri/package.nix
