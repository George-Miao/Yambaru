# Yambaru

Yambaru is a Wayland compositor for Linux. Run it headless, in a nested SDR
window on an existing Wayland desktop, or on an active seat with DRM and
libinput. Automated checks use VKMS. The optional native smoke test uses a
physical display.
See the [implementation plan and checklist](docs/TODO.md), [changelog](CHANGELOG.md),
[target demo](#target-demo), [architecture](#architecture) and [test pipeline](#test-pipeline).

## Desktop quickstart

**Keep niri as your normal session.** Try Yambaru from a spare active
text login, not inside another desktop. This test leaves a shell behind
the compositor. Do not rely on it as a [locked login](#session-lock).
Save your work and keep a second login open for recovery, for example over
SSH. For an independent exit timer, start with the
[manual desktop trial](#manual-desktop-trial-linux). Physical gestures
are not yet qualified. Displays start in SDR by default. You can
[request HDR per display](#output-color-and-protected-windows) at login.
Physical HDR signaling has not been verified.

Launching programs from the desktop, including via autostart and keyboard
shortcuts, requires Linux 5.11 or later or a kernel with `CLOSE_RANGE_CLOEXEC`
support.

From the checkout on [x86_64 Linux with Nix](#build-and-check), run as
your normal user with libseat access, a connected DRM display and a private
`XDG_RUNTIME_DIR` (mode `0700`):

```sh
nix build .#yambaru
./result/bin/yambaru --native --desktop --socket yambaru-0
```

The package provides foot. Nothing launches by default.
Press **Super + Return** to open a terminal. **Super + Q** asks the focused
window to close; **Super + Shift + Q** exits the compositor. If necessary,
use `ps -u "$USER" -o pid,tty,args` from your second login to identify this
exact command and tty, then `kill -TERM PID` with its numeric process ID.

On a native seat, press **Ctrl + Alt + F1** through **F12** to request
the corresponding Linux console. For example, use **Ctrl + Alt + F1**
for tty1. Use **Fn** as well if the keyboard sends media keys by default.
Switching does not quit a regular desktop or unlock it. The seat manager
can deny a switch, and a frozen compositor cannot process the shortcut.
With logind, the active session needs permission to switch VTs. On minimal
NixOS systems this can require `security.polkit.enable = true;`.

- **Super + Page Up / Page Down** goes to the previous or next workspace
  on the active output. Open a terminal on the empty last workspace to
  create another. [Initial window placement](#initial-window-placement)
  can choose a workspace for an app automatically.
- **Super + Shift + Page Up / Page Down** moves the keyboard-focused
  window's home to the previous or next workspace on its controlling
  output, preserving its tags. The desktop follows the window and focuses
  it when shown, regardless of pointer position.
  `move-to-previous-workspace` and `move-to-next-workspace` act
  once on press, never on release or repeat. They do nothing without an
  eligible window or neighbor and never wrap. A maximized or fullscreen
  window on the destination blocks the move rather than hiding your window.
  You can move to the empty last workspace. Empty workspaces are pruned
  as usual, so moving back may not return you to the same workspace.
- **Alt + Tab** [switches recent windows](#switch-recent-windows). Add
  **Shift** to reverse direction or press **Escape** to stay put.
- **Super + Space** switches between scrolling columns and master-stack.
  You can bind [master count and width](#master-count-and-width) controls.
  **Super + arrow** focuses a neighbor. **Super + O** opens the overview.
  Press a card's number to jump to that workspace, or use **Up / Down**
  and **Enter**. See [workspace controls](#workspace-lab-controls) for
  navigation, drag and resize.
- **Super + V** (`toggle-vertical`) scrolls this workspace vertically.
  New windows open below the current band. **Super + Up / Down** moves
  between bands. **Super + Left / Right** moves within a band or cycles
  its tabs. **Super + V** again or **Super + Space** returns to the
  previous layout. Each strip remembers its groups, sizes and scroll position.
- In scrolling columns, **Super + [** (`stack-left`) moves the focused
  tile to the bottom of the previous column. **Super + ]** (`unstack`)
  separates it into a new column on the right at its own saved width.
  Both follow the tile without moving its home or any shared copies.
  Hidden rows, floating windows and apps still starting up are skipped.
- **Super + R** (`cycle-width`) cycles the column through two thirds,
  one third and half the working width. **Super + W** (`toggle-fit`)
  fits it to the available width or restores the previous size. The
  panel stays visible and the window does not enter fullscreen.
- In a split column, **Super + Shift + R** (`cycle-height`) gives the
  focused row two thirds, one third or half the height left after gaps.
  The other rows share the rest, subject to app size limits. Sizing a
  different row replaces the previous request. **Super + Ctrl + R**
  (`reset-height`) returns the whole column to automatic sizing.
- **Super + Tab** (`toggle-tabs`) shows just the focused row in its
  column. **Super + Up / Down** cycles the tabs, wrapping at either end.
  **Super + Left / Right** still goes to the neighboring column. Press
  **Super + Tab** again to restore the split and its row heights.
  Window size limits still apply. Other columns keep their own layout.
- In a vertical strip, **Super + [** joins the band above and **Super + ]**
  separates below. **Super + R** and **Super + W** change the band's height.
  **Super + Shift + R** sets a window's width within a split band and
  **Super + Ctrl + R** restores automatic widths.
- **Super + B** (`toggle-split`) tiles windows in recursive splits. The
  first two sit side by side. Each new window splits the focused tile,
  alternating between side by side and top to bottom. **Super + Shift + B**
  (`rotate-split`) changes the direction of the nearest visible split.
  **Super + Ctrl + B** (`cycle-split`) gives the focused side two thirds,
  one third or half of that space, subject to app size limits.
  Drop a window near another tile's edge to split it on that side. The
  highlighted half previews the direction. Drag with **Super + secondary**
  to resize a divider. Press **Super + B** or **Super + Space** to return
  to the previous layout. Switching back restores the surviving splits.
- [Deck](#deck-layout) keeps a master tile visible beside a tabbed stack.
  Add a `toggle-deck` shortcut to use it.
- **Super + G** (`toggle-grid`) arranges the current workspace in a grid.
  Windows fill each column from top to bottom. Portrait displays favor
  taller columns. Drop on the top or bottom half of a tile to place a
  window before or after it. Grid tiles resize automatically. Floats keep
  their own bounds. Press **Super + G** or **Super + Space** to return to
  the previous layout. Each layout keeps its own order as apps open and close.
- **Super + Shift + Space** floats the focused window or returns it to
  its tile. A new float starts centered, using the app's current size up
  to three quarters of the work area in each direction, subject to the
  app's limits. Move or resize it, retile it, then float it again on the
  same workspace to restore those bounds. Restore a maximized or
  fullscreen window before toggling floating.
- **Super + T** (`toggle-always-on-top`) pins the focused window above
  other windows on this workspace, even over a fullscreen app. Pinning a
  tile floats it. Drag or resize it as usual. Press **Super + T** again
  to return to the previous layer, or **Super + Shift + Space** to retile.
  Unpin before maximizing or entering real fullscreen. A pin stays below
  shell overlays and the lock screen and does not follow other shared copies.
- **Super + Shift + T** (`toggle-sticky`) shows the window on every
  workspace of this display, including the empty last one, without moving
  its home. New copies start floating at the window's saved or centered
  bounds. Existing copies keep their own layouts. This does not pin the
  window above fullscreen apps. Repeat on any copy on this display to
  remove only the sticky copies. A disconnected display's sticky setting
  resumes when that display returns, not on a replacement display.
- **Super + Shift + Minus** (`stash`) hides the focused window on all
  workspaces. **Super + Minus** (`toggle-scratchpad`) shows it on the
  keyboard workspace above pins and fullscreen windows. Press again to
  hide it. Pressing the shortcut twice quickly brings back the same window,
  even if its dismissal is still pending. Use **Super + Ctrl + Minus**
  (`cycle-scratchpad`) to switch between stashed windows. Only one is
  shown at a time. You can move or resize it independently. Switching
  workspaces or minimizing hides it.
  Press **Super + Shift + Minus** on the shown window to return it to its
  original layout and shared workspaces.
- **Super + Shift + M** (`toggle-monocle`) shows one tiled window at a
  time. Panels and floating windows stay in place. With a tile focused,
  **Super + Left / Right** cycles through the mapped tiles and wraps at
  either end. Minimized windows stay out of the cycle. Press
  **Super + Shift + M** again or **Super + Space** to return to your
  previous layout. Monocle does not tell the app it is maximized or fullscreen.
- **Super + M** maximizes the focused window within the work area.
  **Super + F** uses the whole display. Press the same shortcut again to
  restore the window. If you entered fullscreen from maximized, Super + F
  returns to maximized. Super + M has no effect while fullscreen.
- **Super + Shift + F** (`toggle-simulated-fullscreen`) tells the app it
  is fullscreen while keeping it inside its tile or float. This also
  brings a fullscreen game back beside other windows without leaving
  fullscreen in the game. Panels stay visible. The setting belongs to
  this workspace's copy. Press it again or exit fullscreen in the app
  to end simulation. **Super + F** and **Super + M** replace simulation
  with real fullscreen or maximization.
- **Super + H** minimizes the focused window, including its dialogs and
  shared copies. **Super + Shift + H** restores the most recently minimized
  window on the keyboard workspace, even when nothing has focus. Its tile
  or floating bounds stay in place. Exit another window's maximized or
  fullscreen view first if it would cover the restored window.
- **Super + F1** opens [searchable shortcut help](#shortcut-help).
- **Super + P** opens the [SDR screenshot picker](#desktop-screenshots).
  **Super + Shift + P** saves the active output immediately.
  **Super + Ctrl + P** saves just the focused window.

### Deck layout

Deck keeps a master tile on the left and shows one of the remaining
tiles on the right. There is no default shortcut. To use **Super + Ctrl + D**,
add this to the desktop profile:

```toml
[[keyboard.extra_bindings]]
code = 32
modifiers = ["super", "ctrl"]
action = "toggle-deck"
```

Use **Super + Left / Right** to change sides. With the stack focused,
**Super + Up / Down** cycles through its mapped windows and wraps. Visiting
the master leaves the selected tab in place. Drag the divider with
**Super + secondary** to resize it. Deck and master-stack keep separate
window orders and divider sizes. Use the same binding or **Super + Space**
to return to your previous layout.

`yam desktop` reports `deck` after the workspace is shown. A stack with
at least two mapped members reports its active position in the existing
`tab` field. Hidden tabs receive neither input nor frame callbacks on
that workspace. No new indicator is drawn.

### Master count and width

Focus a tiled window in master-stack or [Deck](#deck-layout). Each layout
remembers its own settings on each workspace. These actions have no
default keys. Bind them under `keyboard.extra_bindings`, for example:

```toml
[[keyboard.extra_bindings]]
code = 13
modifiers = ["super", "alt"]
action = "increase-master-count"

[[keyboard.extra_bindings]]
code = 12
modifiers = ["super", "alt"]
action = "decrease-master-count"

[[keyboard.extra_bindings]]
code = 21
modifiers = ["super"]
action = "cycle-master-width"
```

In this example, **Super + Alt + =** moves the first stack tile into
the master column. **Super + Alt + -** moves the last master back.
The focused app keeps the keyboard. The controls leave at least one
master and will not promote the last stack tile. They ignore a change
that would hide the focused app or leave either side blank.

**Super + Y** cycles the master column through two thirds, one third
and half the available width, subject to app size limits. After a custom
divider drag, the next preset is half unless the drag landed on a preset.
Returning to scrolling columns restores the prior widths and position.

### Desktop magnification

To magnify the display under the mouse, add these shortcuts to your
[desktop profile](#desktop-shortcuts). None are bound by default.

```toml
[[keyboard.extra_bindings]]
symbol = "F2"
modifiers = ["super"]
action = "zoom-in"

[[keyboard.extra_bindings]]
symbol = "F3"
modifiers = ["super"]
action = "zoom-out"

[[keyboard.extra_bindings]]
symbol = "F4"
modifiers = ["super"]
action = "reset-zoom"
```

Press **Super+F2** to step through 2x, 4x and 8x, **Super+F3** to step
back or **Super+F4** for 1x. Keep `zoom-out` or `reset-zoom` reachable
in the base bindings of every keyboard layout if you use `zoom-in`.
Removing both ways out on reload restores 1x.

The magnified area follows the pointer across displays. Without a pointer
it starts at the center of the keyboard's display. The cursor grows with
the desktop. A touchscreen or pen follows the image on the panel, not a
pending frame. Magnification does not change app scale or crop screenshots
and shared video. The lock screen, source picker and displays with a live
sharing indicator stay at 1x.

### Shortcut help

Press **Super + F1** (`shortcut-help`) to see the shortcuts for the
current keyboard layout. Type to filter by key, action, mode or trigger.
For example, `shift window` finds rows containing both words. Backspace
removes a character. Use Up, Down, Page Up, Page Down, Home and End to
browse. Escape closes the list. Selecting a row never runs its action.

The list follows keyboard focus, not the pointer. Search stays out of
apps and input methods. Lock and both portal stop shortcuts still work.
Accepting a new profile closes the list. `yam snapshot` reports `help`
only after the panel appears, without the query, labels or selection.
Screenshots and shares omit the panel.

To give a shortcut a searchable name, add `label = "Open notes"` to its
binding. Use 1 to 96 UTF-8 bytes without control characters or surrounding
whitespace. The guide never shows command arguments or scratchpad names
as automatic labels. If you [replace the defaults](#desktop-shortcuts),
keep a `shortcut-help` binding to make the list available.

### Named shortcut modes

A mode turns the next shortcut into a command or opens another list.
There is no default prefix. This desktop example adds **Super + D**.
Release the chord and wait for **Arrange** to appear. Press **G** for
Grid, or press **M** and then **F** in **More** to toggle floating.

```toml
version = 1

[[keyboard.extra_bindings]]
code = 32
modifiers = ["super"]
action = "enter-mode"
name = "Arrange"

[[keyboard.modes.Arrange]]
code = 34
action = "toggle-grid"
label = "Grid layout"

[[keyboard.modes.Arrange]]
symbol = "m"
action = "enter-mode"
name = "More"

[[keyboard.modes.More]]
symbol = "f"
action = "toggle-floating"
```

**Escape** cancels the whole sequence. Page Up and Page Down browse
the list. Press the displayed chord to run a command, not Enter.
Unbound keys and keys pressed before a list appears are ignored. A
command runs once, after the list disappears. Changing keyboard focus,
disconnecting the device or replacing the profile cancels a pending
choice. Lock and both portal stop shortcuts remain available.

The keyboard display shows the list. Apps, input methods and captures
never receive its contents. `yam snapshot` reports `key-mode`, not the
mode name or selection. [Shortcut help](#shortcut-help) also lists modes
and their labels for the active layout.

Home Manager accepts the same lists under
`wayland.windowManager.yambaru.settings.keyboard.modes`. Use at most 32
case-sensitive names of 1 to 32 ASCII letters, digits, underscores or
hyphens. Each list holds 1 to 64 bindings. Includes merge by name and
replace whole lists. Bind every mode to a reachable prefix or chain.
Every layout that can open a list must have a usable shortcut in it.

Mode entries and prefixes use press without a cooldown. A prefix needs
`name` and no `command`. Inside a mode, Escape, Page Up, Page Down, F12,
lock, `stop-sharing` and `stop-global-shortcuts` chords are reserved.
The Alt-Tab switcher, [background shortcuts](#background-shortcuts),
[window assistance](#window-assistance) and recovery shortcuts for
minimized and stashed windows require a
[base shortcut](#desktop-shortcuts).

### Switch recent windows

Hold **Alt** and press **Tab**. Keep holding Alt to browse. Release it to
focus the highlighted window or press **Escape** to cancel. Repeated
presses of Tab or the opening key advance through the original list.
Hold **Shift** to go backward, or use the arrow keys.

| Start with | Windows to show | Action |
|---|---|---|
| Alt + Tab | All displays and workspaces | `switch-window` |
| Alt + Ctrl + Tab | Current workspace | `switch-window-workspace` |
| Alt + Super + Tab | Current display | `switch-window-output` |
| Alt + grave (key above Tab on US keyboards) | Same application ID as the focused window | `switch-window-app` |

The list follows recent focus, with one entry per window family. It can
reveal an offscreen tile or inactive tab. Minimized, hidden and stashed
windows stay out. The number before each name is its workspace; with
multiple displays it reads `display:workspace`. The list stays off
screenshots and screencasts. No other matching window means no switch.
Custom switch shortcuts must include `alt` and use the `press` trigger.
Escape stays reserved for cancelling a switch. The defaults skip switch
chords that your keyboard layout cannot produce. Explicit bindings still
require a reachable shortcut.

### Overview corners

Corners are off by default. To open the overview on the display under the
pointer, enter a configured corner and stay there for 300 ms. Use the
connector names from `yam snapshot`:

```toml
[desktop.overview_corners]
"eDP-1" = ["top-left"]
"DP-1" = ["top-right", "bottom-left", "bottom-right"]
```

The outer three logical pixels on each axis count, even over a panel.
Escape closes the overview. Leave the corner before trying again. Moving
within it, logging in or reloading the profile cannot open it. Typing,
scrolling, a gesture or a button press cancels the wait. Grabs, shortcut
inhibition, presentation mode, lock and fullscreen windows (including
simulated fullscreen) on the pointed or focused display prevent entry.

Use up to 64 connectors and one to four distinct corners per connector.
Included tables merge by connector. To disable corners, remove the entries
from the profile and its includes, then reload.

### Desktop screenshots

In `--desktop`, press **Super + P** and wait for the outline. Drag with the
left button to select a rectangle on one display. Release to save. Click
an outlined window to capture it without changing keyboard focus, or
press **Enter** to save the output under the pointer.

Press **C** to include the picker's white crosshair at the selected point.
It starts off each time. **Esc** or right-click cancels. The picker also
closes after 60 seconds. These controls go to the compositor, not apps.

The two immediate shortcuts follow keyboard focus, not a pointer parked
on another monitor. All three actions can be remapped to a key press:

- `screenshot` opens the picker.
- `screenshot-output` saves the active output.
- `screenshot-window` saves the visible bounds of the focused window
  without letterboxing. No other app shows through its rounded corners
  or translucent areas. A protected window, dialog or missing focus
  produces no file, never a fallback capture of the whole output.

Pixman and Vulkan both save a new sRGB PNG in
`$XDG_RUNTIME_DIR/yambaru-sdr-*.png` (mode `0600`). The compositor log
shows the saved path. Move the file elsewhere before logging out to keep it.

The image contains the ordinary windows of the confirmed workspace.
[Protected apps](#output-color-and-protected-windows), transient windows,
popups, shell panels and client cursors are excluded.
Wait for a stable desktop and stop any active screen share first.
Locking, leaving the seat, changing protection or losing the output
cancels a pending save. If a captured app becomes protected even briefly
while the PNG is being saved, take a new screenshot. The directory must
support unnamed files.
The maximum is 8192 pixels per side and 16,777,216 pixels in total.

These shortcuts neither arm [signal export](#one-shot-sdr-export) nor
allow screen access from `yam` or ordinary Wayland clients.

### Desktop shortcuts

Use only a configuration you trust: it can run programs as your user.
Save **one** of the following examples as `desktop.toml` and append
`--config desktop.toml` to the launch command.

This adds **Super + Shift + N** as another way to move to the next
workspace. It keeps the default navigation, exit, lock and stop-sharing keys:

```toml
version = 1

[[keyboard.extra_bindings]]
code = 49
modifiers = ["super", "shift"]
action = "move-to-next-workspace"
label = "Move to the next workspace"
```

With [Home Manager](#optional-wayland-login), set
`wayland.windowManager.yambaru.settings.keyboard.extra_bindings` to a list
of the same entries. Only the desktop accepts `extra_bindings`, even an
empty list. The move actions, `stack-left`, `unstack`, `toggle-tabs`, `cycle-width`,
`toggle-fit`, `cycle-height`, `reset-height`, `toggle-vertical`, `toggle-grid`,
`toggle-deck`, `increase-master-count`, `decrease-master-count`, `cycle-master-width`,
`toggle-split`, `rotate-split`, `cycle-split`, `toggle-monocle`,
`toggle-floating`, `toggle-always-on-top`, `toggle-sticky`, `toggle-maximized`, `toggle-fullscreen`,
`toggle-simulated-fullscreen`, `minimize`, `restore-minimized`, `stash`,
`toggle-scratchpad`, `cycle-scratchpad`, `toggle-scratch-workspace`,
`zoom-in`, `zoom-out` and `reset-zoom` are also desktop-only.
They run on press, not on release or repeat.

If you bind a floating scratchpad action, keep both `stash` and `toggle-scratchpad`
reachable in every keyboard layout. Return all stashed windows to their
original layouts before removing those shortcuts.

If you bind `minimize`, keep a reachable `restore-minimized` shortcut in
every keyboard layout. Without a restore shortcut the desktop ignores
app requests to minimize. Only the focused top-level window can request
it, outside a grab. Restore minimized windows before reloading a profile
that removes the last restore shortcut.

**Explicit `keyboard.bindings` replaces all defaults.** Omit it to keep
them or set `bindings = []` under `[keyboard]` to clear them. After includes
merge, `extra_bindings` appends to that result. A later `extra_bindings`
list replaces earlier extras; `extra_bindings = []` clears only extras.
A collision in any keyboard layout, including aliases or conflicts with
protected shortcuts, rejects the entire configuration rather than overriding
a shortcut. **Ctrl + Alt + F1** through **F12** are reserved for native
console switching. These physical chords take precedence over modes, app
shortcut inhibition and keyboard remapping.

**Named scratchpad:** add a shortcut such as **Super + N** to launch
a terminal the first time and show or hide that same window thereafter:

```toml
[[keyboard.extra_bindings]]
code = 49
modifiers = ["super"]
action = "scratchpad"
name = "notes"
command = ["foot", "--app-id=notes"]
```

Names are case-sensitive, with 1 to 64 ASCII letters, digits, dots,
underscores or hyphens. Shortcuts sharing a name must use identical
commands. Keep `stash` and `toggle-scratchpad` bound. Removing a named
shortcut leaves the window in the pool. Closing it or returning it to
its original layout frees the name for another launch.

Use a Wayland program that opens its own window on the inherited
`WAYLAND_SOCKET`, not a client that asks a separate server to open one.
The first independent window on that connection becomes the scratchpad.
This overrides initial placement rules, not privacy settings. The program
gets no shell privileges or X11 session credentials. Repeated presses
during startup do not start more copies. If the connection closes or no
window maps within 30 seconds, press again to retry. Switching workspace
or focus before the window opens leaves it stashed rather than taking
the keyboard.

**Replacing defaults:** this alternative starts foot once when the display
is ready, launches foot on **Super + Return** release and keeps **Super + Shift + Q**
to exit. It removes the other defaults, including navigation and **Super + L**.

```toml
version = 1

[desktop]
autostart = [["foot"]]

[[keyboard.bindings]]
code = 28
modifiers = ["super"]
trigger = "release"
action = "spawn"
command = ["foot"]

[[keyboard.bindings]]
code = 16
modifiers = ["super", "shift"]
action = "quit"
```

Each command is a program and literal arguments, not a shell command.
To reload, replace the file and send `kill -HUP PID`. An invalid update
leaves the old settings in place. A held key keeps its original release
action across reload. Autostart changes take effect on the next launch.
For confirmation, [enable `yam reload`](#reload-desktop-settings) at startup.

`--desktop` adds workspaces, shortcuts, autostart and locking to `--native`.
It accepts [window style, motion and hidden callbacks](#window-scene-lab),
not `scene.effect`, window hooks or test input. Plain
[`--native`](#native-input-and-display) starts the basic session without
those desktop features. Both use the same renderer selection and output
color settings. HDR changes how a monitor displays the scene, not which
desktop features are available.

### Terminal replacement

To open an app in place of a focused terminal, add a desktop shortcut.
For example, **Super + Y** opens a new Foot window running `less`:

```toml
[[keyboard.extra_bindings]]
code = 21
modifiers = ["super"]
action = "replace-terminal"
app_id = "foot"
command = ["foot", "--app-id=viewer", "less", "/etc/os-release"]
```

`app_id` must match the focused native Wayland terminal exactly. The
command runs directly, without the terminal’s shell or working directory.
Use a Wayland app that opens its own window on the inherited
`WAYLAND_SOCKET`. The command must stay running for the life of the window.
For a wrapper script, use `exec` rather than starting a background app.
A failed launch leaves the terminal alone. If no window opens within
30 seconds, you can try again.

The first independent window on that connection takes the terminal’s
place only if the same terminal still owns the keyboard on its home
workspace. Switching away during startup lets the app open separately
without taking focus. You can retry as soon as you return. The two windows
keep their own identities, privacy settings and permissions. Close the new
window to reveal the terminal.
If the terminal exits first, the new window stays open.

### Moving columns and workspaces

Bind these desktop actions to your preferred keys. For example, this adds
**Super + Shift + Left / Right** to swap columns, **Super + 2** to switch
workspaces and **Super + Shift + 2** to take the focused column along:

```toml
version = 1
[keyboard]
extra_bindings = [
    { code = 105, modifiers = ["super", "shift"], action = "move-column-left" },
    { code = 106, modifiers = ["super", "shift"], action = "move-column-right" },
    { code = 3, modifiers = ["super"], action = "focus-workspace", workspace = 2 },
    { code = 3, modifiers = ["super", "shift"], action = "move-column-to-workspace", workspace = 2 },
]
```

- Workspace positions start at 1 on the keyboard's output. Positions beyond
  the list select the empty last workspace, without creating gaps. Use
  `move-to-workspace` to move only the focused window. Only these three
  numbered actions take `workspace` (1 to 65535).
- `move-workspace-up` and `move-workspace-down` reorder the current workspace
  without moving the empty tail. `move-column-to-previous-workspace` and
  `move-column-to-next-workspace` follow the whole column. A hidden row or
  conflicting placement blocks the group move instead of splitting it.
- `focus-up-or-previous-workspace` and `focus-down-or-next-workspace` switch
  workspaces when there is no neighbor. `move-window-up-or-to-previous-workspace`
  and `move-window-down-or-to-next-workspace` reorder a row first, then move
  that window across a workspace boundary. Replace the existing arrow bindings
  in `keyboard.bindings` to use these instead of plain directional focus.
- In scrolling layouts, `focus-column-first`, `focus-column-last`,
  `move-column-to-first` and `move-column-to-last` reach the ends of the strip.
  `consume-or-expel-left` and `consume-or-expel-right` stack or separate a row.
  `center-column` and `center-visible-columns` adjust the viewport.
- `increase-column-width`, `decrease-column-width`, `increase-window-height`
  and `decrease-window-height` adjust sizing in ten percentage point steps.
  `switch-focus-layer` moves focus between floating and tiled windows.

Use a press, not release or repeat, for movement, grouping and sizing.

### Grouped workspace switching

Displays switch independently by default. Give connectors the same name
in `[desktop.workspace_groups]` to switch them together:

```toml
[desktop.workspace_groups]
eDP-1 = "desk"
DP-1 = "desk"
```

On a grouped display, select a numbered workspace, step to a neighbor,
confirm a workspace in overview or complete a workspace swipe. The
other display goes to the same position in its own list. If its list is
shorter it stops at its empty last workspace. No windows move between
displays. Keyboard focus follows the display where you made the switch.
Select the same number or confirm the current overview card to bring a
peer back in sync. You can keep typing on the initiating display while a
peer is waiting to show its new workspace.

Use exact connector and group names (1 to 255 UTF-8 bytes, no control
characters or surrounding whitespace, up to 64 connectors). Reloading the
profile or plugging in a display never forces a group switch. Moving a
window or opening it on a new workspace does not switch the other displays.

### Tiled scratch workspace

Bind a key to switch to a temporary workspace on the keyboard's display.
For example, use **Super + Y**:

```toml
[[keyboard.extra_bindings]]
code = 21
modifiers = ["super"]
action = "toggle-scratch-workspace"
```

Press it again to go back. The temporary workspace has its own tiles,
layout and keyboard focus. It appears just before the empty last workspace.
An unused scratch workspace disappears when you leave. If you have opened
windows there, you can still reach them with ordinary workspace shortcuts
even after removing the binding. Closing the last window normally removes
that workspace, just like any other unnamed workspace.

The toggle never switches [grouped displays](#grouped-workspace-switching).
It does not stash windows or require the floating scratchpad shortcuts.

### Window tags

A tag lets a window appear on more than one workspace without moving its
home. Add these shortcuts to a desktop profile to try it:

```toml
[[keyboard.extra_bindings]]
code = 20
modifiers = ["super", "ctrl"]
action = "toggle-window-tag"
name = "Project.A"

[[keyboard.extra_bindings]]
code = 20
modifiers = ["super", "ctrl", "shift"]
action = "toggle-workspace-subscription"
name = "Project.A"
```

1. Focus a window and press **Super + Ctrl + T** to add the tag.
2. Switch to another workspace. Press **Super + Ctrl + Shift + T** to
   subscribe it to that tag. The subscription keeps an empty workspace
   available until you remove it or end the session.
3. Press the same shortcut again to unsubscribe. The window stays at
   home and on any workspace that still matches another tag.

Each window appears at most once per workspace. Removing its tag from
any copy removes that tag everywhere. Use 1 to 64 ASCII letters, digits,
dots, underscores or hyphens. Names are case-sensitive. Both actions run
on press and have no default shortcut. Tags are visible in `yam desktop`
and do not grant screen-sharing permission.

### Check desktop settings

Before trying a login, check your chosen `desktop.toml` example from the
checkout after `nix build .#yambaru`:

```sh
./result/bin/yambaru --check-config desktop.toml
```

`yambaru --check-config PATH` checks version 1 desktop startup settings
offline. Give one explicit path and no other options. It resolves relative
includes from the file that lists them, without searching for a default
profile, accessing a session or launching configured commands.

Check your profile with the same `yambaru` binary you use at login.
[X11](#optional-x11-applications) requires a fixed `xwayland-satellite`
path built into the binary, as in the shipped Nix package.
[Screen sharing](#optional-screen-sharing) and [background shortcuts](#background-shortcuts)
require the optional portal-enabled build. The check neither probes installed tool or daemon
paths nor starts those programs.

Success prints `Desktop settings checked` and exits 0. A file or
settings error exits 1; incorrect usage exits 2. Success does not verify
hardware, PAM or program availability, or mean that a running session
can reload startup-only settings.

### Reload desktop settings

`yam reload` is off by default. **Any same-user client with access to
the IPC socket can trigger it once enabled**, including sandboxed status
readers or clients from another login. Callers cannot supply a file,
settings or commands.

For example, add `ipc_reload = true` under `[desktop]` in the trusted
`config.toml` from [Optional Wayland login](#optional-wayland-login).
Append `--config config.toml` to the quickstart launch command. Then change
`repeat_rate_hz` in `base.toml` from 31 to 37. From the checkout in the
active, unlocked desktop, run:

```sh
./result/bin/yam reload
./result/bin/yam snapshot
```

- Exit 0 and JSON type `reloaded` confirm the session accepted the update
  from its startup file and includes. Input and display changes can take
  effect later. With no keys held, check `native.keyboard.repeat_rate_hz`.
- Exit 1 with `"error":"rejected"` means the previous settings remain.
  Changing `ipc_reload` itself requires a restart. Busy or unavailable
  means the request could not proceed.
- Exit 1 with `"error":"cancelled"`, a timeout or a lost reply leaves the
  outcome **unconfirmed**. The settings may already have taken effect.
  `yam` allows five seconds in total and never retries or sends SIGHUP.
  SIGHUP still works independently of this opt-in.

## Initial window placement

Try this standalone `--desktop` profile to start foot on a preferred
output. From the checkout in the running Yambaru login, run
`./result/bin/yam snapshot` and replace `Virtual-1` with a listed connector.
Use `yam snapshot` only if the matching package is on `PATH`.

```toml
version = 1

[desktop]
autostart = [["foot", "--app-id=placed"]]

[[desktop.rules]]
app_id = "placed"
output = "Virtual-1"
```

Match up to 64 distinct, case-sensitive app IDs. These are client-supplied
strings, not authenticated identities. Give each rule at least one effect:

- `output` selects an exact connector's displayed workspace. If unavailable,
  ordinary output selection applies, with no retry on reconnect.
- `workspace = "new"` uses that output's last empty workspace, reusing an
  empty current workspace. Without `output`, use the ordinary output.
- `floating = true` opens the window floating within the work area.
  Super + Shift + Space can still return it to the tiled layout.

Yambaru checks each independent window once, when its first buffer takes
effect, not at initial configure. A missing or unmatched ID keeps ordinary
placement. Changing the ID or title never retries the match. Dialogs and
popups follow their parent. An accepted SIGHUP changes only future matches.
Rules default to off. A list replaces inherited rules; `rules = []` under
`[desktop]` clears them. Home Manager uses the same fields in
`settings.desktop.rules`.

Yambaru can follow a new workspace only on the same active output while
focus is still current and no lock, grab, modal or other interaction blocks
navigation. Otherwise the displayed workspace stays put; navigate there
yourself.

Run `./result/bin/yam snapshot` in the same login to check the result.
Only for a confirmed, focused, matched ordinary window on the active seat
can it show `native.seat.initial_placement`: `output` (`default`,
`matched` or `unavailable`), `workspace` (`current`, `reused_empty` or
`new`) and `floating` (boolean). It omits protected windows and selector
identities. This records initial placement, not a successful switch or the
current layout.

## Optional Wayland login

Keep niri as the default and follow the [desktop safety and recovery
advice](#desktop-quickstart). The optional
`yambaru-session` package contains `share/wayland-sessions/yambaru.desktop`
and its launcher, `bin/yambaru-session`. Selecting **Yambaru** starts
`yambaru --native --desktop` as the login user. Building it with
`nix build .#yambaru-session` does not register a session.

With this flake available as `inputs.yambaru`:

- **NixOS:** import `inputs.yambaru.nixosModules.yambaru` and set
  `programs.yambaru.enable = true;` to add the entry to an existing display
  manager and configure PAM for swaylock. This does not change the default
  session or enable automatic login.
- **Home Manager:** import `inputs.yambaru.homeManagerModules.yambaru` and
  set `wayland.windowManager.yambaru.enable = true;`. This adds the packages
  for your user, not a system login entry. Under the same option prefix, set
  `package = null;` to use the system installation. `settings` generates
  `yambaru/config.toml`; leave it unset to manage the file yourself.

The launcher looks for `yambaru/config.toml` under an absolute
`$XDG_CONFIG_HOME`, otherwise under `$HOME/.config`. It uses **one** path:
a missing file starts with defaults, while an unreadable or invalid file
stops startup. [Check desktop settings](#check-desktop-settings) before
logging in. The direct tty command above reads a file only with `--config`.
**Only send SIGHUP if the session started with a config file.** Otherwise
restart to pick up a new file.

For example, put these two files side by side. In `config.toml`, replace
`Virtual-1` with the exact connector name from `yam snapshot`:

```toml
version = 1
include = ["base.toml"]

[outputs."Virtual-1"]
mode = "sdr"
scale = 1.5

[keyboard]
repeat_delay_ms = 325
```

In `base.toml`:

```toml
version = 1

[keyboard]
repeat_rate_hz = 31
```

Only `--desktop` accepts `scale`. It defaults to 1 and ranges from 1 to 3
in steps of 1/120. You can reload [signal mode and reference white](#output-color-and-protected-windows),
[color temperature](#display-temperature), [ICC profiles](#display-icc-profiles),
[variable refresh](#variable-refresh)
and [direct scanout](#direct-scanout). Changing scale, rotation, timing or
[mirror source](#presentation-mirrors) rejects the entire update. Restart
the session for those changes.

Each file needs `version = 1`. Include paths are absolute or relative to
the file that lists them, without shell or wildcard expansion. Tables merge
recursively in list order, then the including file takes precedence. Later
arrays replace earlier ones, including `keyboard.bindings` and
`keyboard.extra_bindings` independently. A table cannot replace a
non-table or vice versa. The limits are 64 KiB per regular file, 256 KiB
total, eight levels including the root and 32 file visits including repeats.
Missing includes, cycles, invalid settings or files changed during loading
reject the whole update. A rejected reload keeps the previous settings.

### Display temperature

Set the white point separately for each connector. For example, to warm
one monitor while leaving the others at their normal white:

```toml
[outputs."DP-1"]
temperature_kelvin = 3500
```

Use whole kelvins from 2000 to 10000. Lower values look warmer and higher
values look cooler. Remove the setting or use `6500` for no adjustment.
[Reload the desktop profile](#reload-desktop-settings) after saving.
`yam snapshot` reports each connector's setting under
`native.outputs[].temperature_kelvin`.

The adjustment dims selected color channels. It works on SDR and HDR
outputs without changing reference white, the monitor mode or colors sent
to screenshots or screen sharing. A temperature change alone does not
interrupt a share. It does not calibrate the panel.

### Display ICC profiles

Use a profile measured for the named monitor. Only the desktop accepts it.

```toml
[outputs."eDP-1"]
icc_profile = "/etc/color/Framework.icc"
```

Use an absolute path, not `~` or a shell variable. [Check the settings](#check-desktop-settings)
with the file in place, then [reload](#reload-desktop-settings). Reload also
rereads a replaced file at the same path. A missing, unreadable or unsupported
profile rejects the entire update, including for disconnected outputs. Remove
`icc_profile` and reload to restore the normal display transfer.

Use an ICC v2 or v4 RGB monitor profile with D50 XYZ colorants and monotonic
channel curves. LUT profiles and separate video-card gamma tables are not
supported. Use sampled curves with up to 65,536 entries or parametric
curves with exponents from 1/8 to 8. Curves must span at least half the
linear range. A regular file can contain up to 1,024 tags in 4 MiB. Up to
16 connectors may specify profiles, counting at most 16 MiB in total,
including repeated paths.

The compositor applies [temperature](#display-temperature) first, then the
monitor's matrix and inverse curves. This requires composition on that
monitor. PQ output bypasses the profile. If an HDR request falls back to
SDR, the profile applies. Screenshots and shares keep their own colors;
reloading only the profile does not interrupt a share. `yam snapshot`
reports `native.outputs[].icc_configured`, not the file path or a panel
measurement. Check the presented signal separately.

### Presentation mirrors

For a projector or second monitor, add a `mirror_of` entry to the
`--native --desktop` profile before login. Use exact connector names from
`yam snapshot`. For example, keep the laptop interactive and present its
public workspace on HDMI:

```toml
version = 1

[outputs."HDMI-A-1"]
mirror_of = "eDP-1"
mirror_private_apps = ["org.example.Chat"]
```

The projector has no workspace or input of its own. It is not a screenshot
or sharing target. The view excludes the pointer, wallpaper and bar,
notifications, popups, transient windows, desktop zoom and lock UI.
A window shared across displays is visible only on a mirror of its owner,
not on a mirror of a preview. Local focus and urgency rings stay off the
projector. It goes black in overview, on lock or when the source name is
missing or ambiguous. It follows the same connector after replug.

[Protected apps](#output-color-and-protected-windows) stay hidden everywhere
outside the local desktop. `mirror_private_apps` adds exact, case-sensitive
app IDs for this projector only. These IDs are client-supplied, not proof of
identity. [Reload](#reload-desktop-settings) to change the extra list without
changing a screenshot or portal share. Changing `mirror_of` requires a new
session, even when the projector is unplugged.

The source may use fractional scale. Each mirror fits the full view with
black bars as needed and uses its own rotation, timing, signal, temperature
and [ICC profile](#display-icc-profiles). Keep the mirror at scale 1,
leave `direct_scanout` off and use `vrr = "off"` or `"always"`. Multiple
mirrors may name one source, but not another mirror. The source uses
composition while mirrored.

In `yam snapshot`, the mirror's `presented_frame` identifies its own
confirmed flip, including black. `mirrored_frame` identifies the source `generation`
and `frame` actually copied. A slower mirror can skip source frames. No
source sample is reported for a blank, locked or disconnected view.

### Variable refresh

Adaptive refresh (VRR) is off by default. Set it per monitor and
[reload the desktop profile](#reload-desktop-settings):

```toml
[outputs."DP-1"]
vrr = "fullscreen"
```

- `"off"` uses fixed refresh.
- `"always"` requests VRR while the output is ready and the session is unlocked.
- `"fullscreen"` is desktop-only. It waits for a fullscreen window to
  reach that monitor, not just a request from the app. Leaving fullscreen,
  completely covering the app with pinned windows, opening the overview,
  showing an upper layer-shell surface or locking returns the output to
  fixed refresh. A small pin can leave the app eligible.

VRR does not select a different [display timing](#display-timing). A monitor
without driver support continues at fixed refresh. `yam snapshot` reports
`native.outputs[].vrr` with the requested policy, capability, last verified
`active` value, `pending` transition and `inactive_reason`. For example,
`no-fullscreen` means the policy is waiting for content; `unsupported` means
the display path cannot enable VRR. `active` is not a panel frequency reading.

If an atomic test or commit rejects an enable, Yambaru retries the frame
at fixed refresh. If a frame reaches the monitor but cannot be verified,
Yambaru withdraws input and workspace status there until it presents a
verified replacement. If disabling fails, `restore` can appear
with `active = true` because the previous enable was the last verified
state. Reconnect the display if its fixed-refresh restart fails.

### Render on another GPU

The desktop normally uses Vulkan on the GPU driving the monitors, or Pixman
if it cannot use that device. To try another GPU at login, supply its Linux
DRM render node (`renderD128` through `renderD191`), not a `cardN` device
or a symlink. Linux can reuse higher numbers for primary devices.

```toml
[desktop]
render_node = "/dev/dri/renderD129"
```

This does not move monitors between cards or change which GPU apps use.
`--check-config` checks the path, not the hardware. If the node is missing,
inaccessible or unsupported, startup continues with the normal selection.
Changing or removing the preference requires a new login. On reconnect,
the compositor verifies the renderer again rather than moving live buffers
to another device.

In `yam snapshot`, each `native.outputs[]` entry reports `drm_primary` for
the display and `drm_render` only for an accepted preference. These numbers
can differ on one GPU. `cross_device = true` means frames are composed and
copied to the display after rendering completes. This costs bandwidth and
rules out [direct scanout](#direct-scanout) and asynchronous flips. Check
`cross_device` even when there is no failed scanout attempt to report.

### Direct scanout

By default Yambaru composes every desktop frame. To let a fullscreen
app supply the display buffer directly, enable this per monitor and
[reload the desktop profile](#reload-desktop-settings):

```toml
[outputs."DP-1"]
direct_scanout = true
```

This requires a Vulkan desktop, an unrotated SDR output at scale 1,
`white_nits = 203`, `temperature_kelvin = 6500`, no ICC profile and a single
unobscured fullscreen surface. The surface must use an opaque, linear XRGB8888
DMA-BUF in sRGB, starting at offset zero, with exactly the output's pixel
dimensions. A fullscreen request alone is not enough. The pointer must be
off the output or hidden. Overlays, protected content, mirrors, captures, effects,
[desktop magnification](#desktop-magnification), HDR and other color
adjustments require composition.

`yam snapshot` reports `native.outputs[].direct_scanout` per monitor:
`requested` is the setting, `active` describes the last confirmed flip,
and `reason` explains a fallback. During a transition the old buffer can
still be active. `no-buffer` means there is no eligible client buffer for
this frame. The next matching commit can try again. Set
`direct_scanout = false` to return to normal composition.

### Asynchronous flips

To let a game trade tear-free presentation for a shorter wait between
frames, opt in on its monitor and reload:

```toml
[outputs."DP-1"]
direct_scanout = true
allow_tearing = true
vrr = "off"
```

`allow_tearing` defaults to `false`. Enabling it requires direct scanout
and fixed refresh. A conflicting profile is rejected, including on reload.
Only an eligible [direct scanout](#direct-scanout) buffer whose surface
committed the `async` hint through `wp_tearing_control_v1` can use this
path. The first direct flip is synchronized. The compositor can request
an asynchronous replacement on a capable DRM device. A refusal falls
back to synchronized direct scanout, then composition if necessary.
Composited frames never request tearing.

In `yam snapshot`, `native.outputs[].direct_scanout.allow_tearing` reports
permission. `async_active` reports a latched asynchronous submission, not a
pending request, observed tearing or a latency measurement. Async feedback
uses an estimated completion time, not the previous vertical retrace. Only a
matching flip releases the next frame. Revoking permission stops new asynchronous
requests without rewriting the result for an image still on screen.

A rejected buffer falls back to composition on the same frame. For an
otherwise eligible fullscreen image, the Vulkan fallback preserves the
original 8-bit RGB values, including bright whites, even with direct
scanout disabled. Yambaru still keeps a separate copy for recovery and
capture. A direct flip avoids the final desktop composition, not every
copy or every source of latency.

### DRM leasing

For a VR headset on the same graphics card as the desktop, opt in before login:

```toml
[desktop]
drm_lease = true
```

This is off by default. **Any ordinary Wayland client in this session can
request a lease without another prompt.** A lease lets that client set the
mode and present directly on the leased connector. The kernel must mark it
as non-desktop, and it needs an unused display controller and primary plane.
An ordinary monitor cannot be leased. One client at a time can lease one
or more eligible connectors. Changing this setting requires a new login.

The desktop uses `wp_drm_lease_device_v1` only after a confirmed desktop
frame. If there is no eligible route, the application cannot obtain a lease.
Disconnecting the app, unplugging the headset, locking the desktop or
leaving the VT revokes its lease. Returning to the desktop does not restore
an old lease. The app must request a new one from the current offers.

**Leaving the VT is not a privacy cover for a headset.** Linux can remove
mode-setting access before Yambaru can blank the display. The last image
may stay visible until Yambaru regains control and clears it. No new lease
can use that route until cleanup succeeds.

### Display timing

By default Yambaru chooses the display's preferred usable mode. To try
another mode, set `timing` on the exact connector in your desktop profile.
Use physical pixels and an integer rate in millihertz. For example:

```toml
[outputs."DP-1"]
timing = { width = 1920, height = 1080, refresh_mhz = 60000 }
```

The display must advertise that progressive timing. A 59.94 Hz mode
(`59940`) does not match `60000`. Yambaru tests the mode before applying
it and checks it again on reconnect and VT return. Changing the setting
requires a new login, not a reload.

Check `width`, `height`, `refresh_mhz` and `presented_frame` under
`native.outputs` in `yam snapshot`. A non-null frame confirms that a
frame reached scanout. If Yambaru returns to the default mode,
`timing_fallback` explains why: `unavailable` for no exact match,
`rejected` for a mode that could not be set up or verified, or
`presentation` if the first desktop frame failed. The offline profile
check cannot tell which timings a monitor accepts.

### Frame rate

The desktop has no counter by default. To show one in the lower left
corner of each display, add this to your profile and reload:

```toml
[desktop]
show_fps = true
```

The rate counts completed presentations, not application renders or the
configured refresh rate. It uses up to 32 flips in the last second on that
output. `-- FPS` means there is no recent pair to time. The counter updates
on the next repaint, never wakes an idle desktop, and is not included in
screenshots or screen shares. Set `show_fps = false` to hide it again.

`yam snapshot` reports the display card (`drm_primary` as its Linux
`[major, minor]` device numbers), `backend` (`vulkan` or `pixman`), `fps`
and the latest interval in microseconds (`last_frame_us`) in
`native.outputs`, even when the counter is hidden. A one-second gap, a lock,
an inactive session or an asynchronous flip invalidates the timing. Two
measured flips are needed to report a rate again. For a local trace, run this from a terminal in the
session and stop with Ctrl+C. It records only output timing, not input or
window details:

```sh
while sample=$(yam snapshot); do
  printf '%s\n' "$sample" | jq -c '.native.outputs[] | {time: now, connector, backend, fps, last_frame_us}'
  sleep 0.25
done > fps.jsonl
```

### Display rotation

Set `rotation` per connector before login. Use `0` (the default), `90`,
`180` or `270` degrees counterclockwise. For example, if you mounted a
landscape panel with its top edge on the right:

```toml
[outputs."DP-1"]
rotation = 90
scale = 1.5
```

Keep the physical width and height in `timing`. A 1920x1080 panel in this
example has a 720x1280 logical desktop and produces upright 1080x1920
screenshots. `yam snapshot` reports the physical timing and `rotation`
separately. Changing rotation requires a new login.

## Screen-reader feedback

To hear workspace and keyboard focus changes, enable announcements in the
[login profile](#optional-wayland-login):

```toml
version = 1

[desktop]
screen_reader = true
```

This setting is off by default. Home Manager accepts the same option under
`wayland.windowManager.yambaru.settings.desktop`. Set it to `false` to
turn off an included setting. Changing it requires a new login.

Use an AT-SPI screen reader such as Orca on the same session bus. On NixOS,
set `services.gnome.at-spi2-core.enable = true;` if the accessibility bus
is not already enabled. Yambaru sends announcements to the reader. It does
not start a reader or change the system's accessibility settings.

Display and window numbers identify them within the login. Workspace
numbers follow the order on that display. The overview and Alt-Tab report
the confirmed selection. A panel hiding the overview numbers disables
numeric jumps, not announcements. Shortcut help, keyboard modes and
private pickers announce their controls. Messages use numbers and fixed phrases,
not window titles, app IDs, key presses, search text or custom labels.
Other listeners on the accessibility bus can hear those messages too.
Locking or leaving the session stops further announcements.

The Nix package includes the windowless AT-SPI bridge. For a source build,
compile `nix/announce.c` with the flags from `nix/announce.nix` and set
`YAMBARU_ATSPI` to the trusted executable's absolute path when building
Yambaru. There is no runtime `PATH` lookup.

## Optional clipboard manager

By default, apps need keyboard focus to read or replace the clipboard
and primary selection. For a clipboard manager that supports
`ext-data-control-v1`, set `clipboard_manager` under `[desktop]` in the
[login profile](#optional-wayland-login). Supply one literal argument list
starting with the absolute path to the executable.

```toml
[desktop]
clipboard_manager = ["/usr/local/bin/my-clipboard-manager"]
```

Trust this program with everything you copy or select, including passwords.
It can read and replace both selections in the background. Yambaru sends
the data directly between clients and keeps no history. Locking or leaving
the desktop blocks new transfers but cannot recall data already sent.

The manager must stay in the foreground and use the inherited
`WAYLAND_SOCKET`. Opening the public display instead gives no background
access. Panels and ordinary startup commands do not get this permission.
The manager starts once per login. Its grant ends when it exits. Changing
the command requires a new login. Use `clipboard_manager = []` to clear
an included setting.

## Optional X11 applications

X11 support is off by default. For rootless X11 windows alongside Wayland
apps, set `xwayland = true` under `[desktop]` in a version 1
[login profile](#optional-wayland-login). Set it to `false` to override
an included setting. Restart the session to change this option; changing
it on reload rejects the whole update.

The Nix package supplies `xwayland-satellite` and Xwayland. The system
must already provide `/tmp/.X11-unix` owned by `root:root` with mode
`1777`. Yambaru also needs access to its own `/proc/self/fd` via procfs
to create the X11 socket in that directory. Without this access or a free
local display, X11-enabled startup fails rather than placing the socket
elsewhere.

Launch X11 apps through `autostart`, a `spawn` shortcut or a terminal
started that way. Only ordinary commands inherit the session's X display
and authorization, not `shell` clients or the locker. Yambaru does not
update systemd or D-Bus activation environments. **X11 clients share one
X server and are not isolated from each other.**

Monitor scales affect X11 window geometry and pointer coordinates. X11
apps can still use a single DPI for text: the bridge advertises the lowest
detected scale to those apps. On a higher-density monitor their text may
look smaller than in a native Wayland app.

You can drag files between compatible X11 and native Wayland apps in
either direction with the primary pointer button. Both ends must support
Copy. The packaged bridge passes one `text/uri-list` of up to 64 KiB, not
file contents. Releasing outside a willing target cancels the drag. Move
and other formats are not supported.

The bridge starts on demand while the desktop is active and unlocked.
If it exits, new connections can restart it, but existing X11 apps may
need relaunching. For source builds, set `YAMBARU_XWAYLAND_SATELLITE`
at compile time to the absolute path of a trusted executable that can
find Xwayland. Use the packaged bridge or an equivalent build that pairs
the X11 window with its committed Wayland surface in either order. The
package also uses the standalone logger even with `-listenfd`, not the
integrated syslog logger. There is no runtime `PATH` fallback for the bridge.

## Session lock

**Manual and idle locking require Linux 5.11 or later or a kernel with
`CLOSE_RANGE_CLOEXEC` support.** Without it, Yambaru can cover the displays
but every attempt to start swaylock fails. If no compatible locker can
start, you may have to end the session and lose unsaved work.

**Before using manual or idle locking**, make sure the login account can
authenticate through the system's `swaylock` PAM service. The Nix package
provides a pinned swaylock, but neither building it nor enabling Home
Manager sets up PAM. The [NixOS module](#optional-wayland-login) does.
A source build without a fixed `YAMBARU_LOCKER` path at compile time looks
for swaylock in `/run/current-system/sw/bin`, then `/usr/bin` if missing.
It never searches `PATH`.

Use a trusted login that ends when the compositor exits, not one that
returns to an open shell. Physical suspend, VT switching and everyday DRM
use still need hardware testing. Yambaru does not lock on suspend by default.

- On `--native --desktop`, **Super + L** locks on press, even when an app
  inhibits shortcuts. Holding the keys does not repeat the request. With
  replacement bindings, restore the default with `code = 38`,
  `modifiers = ["super"]` and `action = "lock"`. Use no command, release
  trigger or cooldown.
- Automatic locking is off by default. For five minutes of inactivity, set
  `idle_lock_seconds = 300` under `[desktop]`. Use an integer from 1 to
  86400, or omit the setting to disable it. Changes apply on a successful
  reload. A visible app's idle inhibitor can postpone automatic locking.

Yambaru blocks application input and waits for every connected display to
show an opaque cover before acknowledging the lock. Only swaylock on its
private connection can unlock. If it fails to start or exits unexpectedly,
the desktop stays covered and Yambaru retries with increasing delays.
A black screen alone does **not** mean the locker is ready. After swaylock
authenticates and requests unlock, input returns only after the desktop
has been redrawn. Release keys held across the transition before using them
again.

### Locked display standby

To turn off the displays after 30 seconds of inactivity at the lock screen,
set `lock_display_off_seconds = 30` under `[desktop]`. Use 1 to 86400 whole
seconds, or omit this setting to leave displays on. This is independent of
`idle_lock_seconds` and applies after a successful reload. It does not lock
the desktop on its own or suspend the computer.

The countdown starts only when every output has shown the lock cover.
Move the pointer or press and release a key to wake the displays. Wait for
the locker to reappear before typing: wake input is discarded. Yambaru
rechecks the connectors and waits for fresh lock frames without moving
workspaces off a sleeping display. A driver can reject standby without
unlocking the session.

### Presentation mode

To pause automatic locking and idle notifications across all displays,
add an explicit shortcut to your [desktop profile](#desktop-shortcuts).
There is no default binding. For **Super + Shift + I**:

```toml
[[keyboard.extra_bindings]]
code = 23
modifiers = ["super", "shift"]
action = "toggle-presentation"
```

Press once to start and again to stop. There is no on-screen reminder.
`yam waybar` adds `Presenting` to the layout and `yam desktop` includes
`"presenting":true` in `state` only while active.

**Lock manually before walking away.** Super + L and `yam lock` still
work. Locking, losing the last active display or successfully reloading
the profile ends presentation mode. Normal idle timeouts start afresh
once no visible app is inhibiting idle. This setting does not prevent
system suspend.

### Lock command and optional sleep hook

From the same `--native --desktop` login, `yam lock` requests the same
protection as **Super + L** over the [session socket](#run-a-session).
It exits 0 only after printing a matching JSON reply with `"type":"locked"`
and the session `epoch`. This confirms an opaque cover on every current
display with the seat active, not a ready password prompt or successful
authentication. Repeating the request does not restart the locker.
There is no `yam` unlock command.

The compositor waits up to four seconds for coverage; the command allows
five seconds overall. A nonzero exit means coverage was not confirmed.
Failure or disconnection does not undo a lock already requested.

To handle logind's lock requests and request a lock before sleep, use
swayidle with logind support. With `swayidle`, `sh` and `yam` on a trusted
login `PATH`, add this entry to the ordinary `[desktop]` autostart list,
not `shell`. Keep any other entries in the same list.

```toml
autostart = [
  ["swayidle", "-C", "/dev/null", "-w",
   "before-sleep", "yam lock", "lock", "yam lock"],
]
```

This starts on the next login without loading other swayidle settings.
Check that swayidle is associated with the intended logind session and
that `yam` targets that login's socket. Swayidle runs the two fixed hook
commands through `sh`; it has no unlock hook here.

Logind must allow your login to take a sleep delay inhibitor. On minimal
NixOS this may require `security.polkit.enable = true;`. Starting swayidle
is not confirmation. Before relying on the hook, verify that
`systemd-inhibit --list` shows your swayidle process with `WHAT` set to
`sleep` and `MODE` set to `delay`.

**Logind's sleep delay is finite.** With `-w`, swayidle 1.9.1 waits for
the command to exit, not for success or authentication. It releases the
delay inhibitor even on failure. If the hook fails or the delay expires,
sleep can proceed without protection. Do not rely on this hook alone for
a locked screen on resume.

## Optional screen sharing

Sharing is off by default. Use a fresh [Yambaru login](#optional-wayland-login)
on Linux 5.11 or later with pidfd support. A competing desktop portal on
the session bus can prevent sharing. Yambaru does not replace it or change
the bus activation environment.

Sharing requires a PipeWire server version 1.6 or newer. Each stream
allows only one attached receiver at a time, even while paused. If the
server cannot confirm exclusive access, sharing is unavailable.

1. In the NixOS module, set `programs.yambaru.enable = true;` and
   `programs.yambaru.portals.enable = true;`. This selects the portal
   build for Yambaru only. It requires `xdg.portal.enable`,
   `services.dbus.enable`, `services.pipewire.enable` and
   `services.pipewire.wireplumber.enable` to be enabled separately.
2. Set `screencast = true` under `[desktop]` in your version 1 profile.
   With Home Manager, use `package = null;` and
   `settings.desktop.screencast = true;` under `wayland.windowManager.yambaru`.
   The stock package rejects this opt-in. Restart to change it.
3. If replacing the default shortcuts, include a stop key in
   `keyboard.bindings` or `keyboard.extra_bindings`, for example
   `code = 31`, `modifiers = ["super", "shift"]` and
   `action = "stop-sharing"`. Every layout needs a reachable stop key
   that acts on press without a command or cooldown.

When an app requests XDG ScreenCast, choose a source and press **Share**.
Nothing is preselected. **Alt + 1** through **Alt + 9** select rows.
**Alt + S** confirms a selection. **Escape** cancels.

- **Entire monitor** includes newly opened windows on that monitor. The
  cursor appears only if requested and permitted.
- **Window N** shares just that application window at its displayed
  position on a monitor-sized canvas. Other windows and the pointer stay
  hidden. Numbers match the desktop's window numbers, not row positions.
  The chooser receives no application names or window titles. If the
  selected window stops being eligible, sharing ends. Reopening a window
  under the same number does not restore permission.

The requesting app decides what kinds of sources to request. A request for
an embedded pointer can only share a monitor. If a window disappears while
it is offered, request sharing again rather than choosing a replacement by
number.

A red border appears on the selected monitor before the first frame is
sent. The stop key (default **Super + Shift + S**) cancels a prompt or
stops the stream even if an app inhibits shortcuts.
Locking, leaving the active seat or changing displays, modes or scale also
cancels pending and active requests.

### Switch an active share

Bind `switch-sharing` to change the source without starting another call.
It has no default shortcut. For example, add this to your profile:

```toml
[[keyboard.extra_bindings]]
code = 31
modifiers = ["super", "ctrl", "shift"]
action = "switch-sharing"
```

Press **Super + Ctrl + Shift + S** to stop sending the current source.
Choose another window for a window stream, or a monitor for a monitor
stream. The receiver gets a black frame while you decide. It may retain
an earlier image it already received. No new source is sent until you
select a row and press **Share**. Cancelling ends the stream instead of
restoring the old source. To change from a monitor to a window or vice
versa, stop and start a new share.

**Pausing in the app is not Stop Sharing.** The same connected stream can
resume without asking again. Use the Stop Sharing shortcut to end it.
Reconnecting after the stream ends requires fresh approval.

One source streams over PipeWire at up to 15 fps in SDR. Only ordinary
top-level windows without a parent and their permitted content are
eligible. The stream excludes
[private apps](#output-color-and-protected-windows), transient windows,
popups, shell panels and notifications, input methods, drag icons, workspace
strips, previews, indicators and the lock screen. This cannot hide content
drawn inside a shared window. App IDs are not proof of identity. Sharing
never gives the receiver control of your input devices.

If a window or client cursor becomes protected while its pixels are on
the way to the receiver, the compositor clears the pending copy and ends
that stream. Sharing again requires fresh approval. An app that was already
masked does not end the stream.

## Background shortcuts

An app can use an action such as push-to-talk while another window has
focus. This is **off by default**. Use the [portal-enabled package](#optional-screen-sharing)
and a fresh login. You do not need to enable `desktop.screencast`.

The profile is your permission. There is no additional prompt. Replace
`org.example.Voice` and `talk` with the exact app and action IDs used by
your app's XDG GlobalShortcuts request. For example:

```toml
version = 1

[desktop]
global_shortcuts = true

[[keyboard.extra_bindings]]
code = 21
modifiers = ["super"]
action = "global-shortcut"
app_id = "org.example.Voice"
name = "talk"

[[keyboard.extra_bindings]]
code = 23
modifiers = ["super"]
action = "stop-global-shortcuts"
```

- In this example **Super + Y** holds the action on a US keyboard.
  **Super + I** revokes the grant even if the focused app inhibits shortcuts.
  Neither binding has a default. Both must use a base key press without a
  cooldown. The action requires Super. Every layout must have a stop key.
  Configured chords stay reserved even when the app is not running.
  If a key changes with your keyboard layout, the app gets the chord for
  each layout in profile order.
- Focus the requesting app before it binds. The portal caller must be the
  process that owns the focused native Wayland window, with the same app ID.
  Host app IDs are not proof of publisher identity. Use only trusted apps.
  Background-only processes and helpers in a different process cannot bind.
- One app session can bind at a time. Version 1 accepts up to 32 action IDs
  per request. Only configured pairs bind. An app cannot choose a different
  key or receive ordinary input through this interface.
- Lock, seat loss, closing the window or changing its app ID, disconnecting
  the client and replacing the keyboard profile end the grant. The app must
  bind again after these events or a shortcut service restart.
  To withdraw permission, remove the action and reload, keeping the stop
  key. Changing `desktop.global_shortcuts` itself requires a new login.

## Window assistance

For a local navigation aid, bind a trusted program to an exact app ID.
There is no default binding, public input socket or network service.
You do not need portals, screen sharing or background shortcuts.

```toml
version = 1

[[keyboard.extra_bindings]]
code = 49
modifiers = ["super"]
action = "assist-window"
app_id = "org.example.Reader"
command = ["/absolute/path/to/your-navigation-helper"]
```

Replace both the app ID and executable. This example uses **Super + N**
on a US keyboard. Use a free base chord containing Super, on press with
no cooldown. Arguments are literal. A helper runs as your user, not in a
sandbox. Only configure a program you trust. An app ID is a selector,
not proof of who published the app.

Focus the intended native window, press the chord and release every key
within ten seconds. The chord must come from a live physical keyboard.
The window must be visible, public and still focused. A preview, popup,
attached dialog, grabbed or inhibited seat, active input method field or
managed X11 client cannot receive a grant. An unconfirmed focus change
pauses delivery. **Use the physical keyboard, pointer or touchpad to take
over.** Losing focus, changing the app ID or its privacy status, replacing
the keyboard profile, locking, leaving the seat or disconnecting the helper
ends the grant. It never follows another window of the same application.
Each use needs fresh approval. A grant lasts at most five minutes.

This is a restricted navigation interface, not general desktop control:

- The direct child receives `WAYLAND_SOCKET` for a private registry, not
  the desktop display. It sees only a keymap seat and version 1 of
  `zwp_virtual_keyboard_manager_v1` and `zwlr_virtual_pointer_manager_v1`.
  Use one device of each kind at most. Return the supplied sealed XKB
  keymap descriptor unchanged. The seat sends no physical input events.
- Use one unmodified arrow, Home, End, Page Up or Page Down at a time.
  Its symbol must match the current layout. A key held for two seconds
  ends the grant. No text, modifier keys or compositor commands.
- With the pointer already over the approved root surface, send a single
  relative motion or wheel axis per frame. Motion stays on that surface
  and is limited to 64 logical pixels per axis. No clicks, absolute
  positioning or focus changes. Unsupported input ends the grant.
- Bind each manager once. A helper may send up to 240 device requests
  per second, with at most 32 input events queued and 16 recipients per
  device. Exceeding a limit ends the grant.

## Pick a window

To let a script ask which window you mean, put this in the [desktop
profile](#optional-wayland-login) before login:

```toml
version = 1

[desktop]
ipc_pick = true
```

This is off by default. **Any same-user client with access to the IPC socket
can open the picker once enabled.** Only confirm requests you expect. The
setting also works in Home Manager. Changing it requires a new login.

Run `yam pick-window`, point to a window and left-click its outline. When
**Window selected** appears, press **Enter** to share its ID. A click alone
never shares it. Escape or a right-click cancels, as does moving off the
selected window. The request expires after 60 seconds. No screenshot is
saved and keyboard focus stays with the original application.

On success the command prints one `picked-window` JSON reply. Match its
`epoch`, `output`, `workspace` and `window` to [desktop status](#desktop-status-and-waybar).
Each key includes its slot and generation. No title or app ID is included.
Only the displayed copy accepting input can be selected. Protected windows,
dialogs, popups and panels cannot be selected. A busy, disabled, cancelled
or interrupted request exits unsuccessfully. Discard partial output.

## Pick a color

To let a script ask for a single pixel, enable `ipc_pick_color` in the
[desktop profile](#optional-wayland-login) or Home Manager before login:

```toml
version = 1

[desktop]
ipc_pick_color = true
```

This is independent of `ipc_pick`. Both are off by default and cannot be
changed by reload. **Any same-user IPC client can open an enabled picker.**
Only confirm requests you expect. One picker can run at a time.

Run `yam pick-color`. Point at a public window, left-click the pixel and
keep the pointer still. Check the **sRGB #RRGGBB** preview. Press **Enter**
to share that exact color, not a later refresh of the window. Escape,
right-click, moving to a different pixel or a 60-second timeout cancels it.
A protected window, a panel or the desktop background cannot be selected.
If any window that contributed to the pixel becomes private before confirmation,
the request is cancelled. This includes windows behind a translucent surface.

The command returns one `picked-color` JSON reply on success. `space` is
`"srgb"`; `rgb` holds red, green and blue bytes in that order. The sample
matches an output screenshot after masking private content, even on an HDR
display. It excludes the pointer and the preview. The reply includes the
session `epoch`, not the window ID or coordinates. No image is saved, no
clipboard is changed and focus stays with the original application. Ignore
partial output or a nonzero exit status.

## Desktop status and Waybar

In a `--native --desktop` session, use `yam desktop` for one JSON snapshot
or `yam desktop --watch` for the current snapshot followed by changes.
After `nix build .#yambaru`, run `./result/bin/yam desktop` or `./result/bin/yam desktop --watch` from the checkout unless `yam` is on `PATH`.
Each line with `"type":"desktop"` replaces the entire `state`, even if
`revision` skips ahead. Revisions are separate from `yam subscribe`.
Discard state and keys on error, disconnect or a new `epoch`.

`yam desktop` reports no outputs while locked or inactive. Under lock,
`yam snapshot` still lists outputs but hides workspace and live input
details. `native.lock` is `covering` or, once all displays are covered and
the locker has keyboard focus, `ready`. Neither a black screen nor `ready`
confirms PAM authentication. If locking cancels a snapshot or interrupts
its transfer, discard stale and partial data and request a fresh snapshot.

On each entry in `state.outputs`,
`displayed` gives the confirmed workspace, layout and overview, or `null`
before presentation. The ordered `workspaces` list, subscriptions and tags
describe policy, not visibility. `minimized` is present and true on each
copy of a minimized window. A placement's `displayed`, `controller` and
`focused` flags distinguish a visible copy from the one receiving input.
Only the displayed tab of a group has a `tab` field. For example,
`{"position":2,"count":3}` denotes the second of three mapped tabs.
The Waybar tooltip shows `Tab: 2/3` for the focused group. Hidden tabs
and lone windows have no tab field. The stream omits titles and app IDs.
Waybar labels vertical strips `vertical` and recursive splits `split` once displayed.
For vertical strips its tooltip describes the two swipe directions.

### Gesture and grab diagnostics

Use `yam snapshot` in the same login to inspect `native.seat`. These
observations appear only on explicit requests, not in `yam subscribe`.

- `last_gesture` reports the most recently started `swipe`, `pinch` or
  `hold`, its `fingers`, its `route` at the start and its current `state`
  (`active`, `ended` or `cancelled`). Four fingers route to `navigation`.
  Residual three-finger swipes are `reserved` for native drag; other
  gestures route to `client`. A three-finger drag itself produces button
  and motion events, not a swipe. Classification does not prove that an
  app received the gesture or that a workspace switched. Check the
  displayed workspace and its `switches` counter for the latter.
- `grab_owner` distinguishes an `implicit` pointer press, a `popup`,
  a file or other `data_device` drag, a freeform `window` operation or
  a `workspace` interaction such as Super+drag. `draining` means the
  compositor is consuming remaining releases. A workspace drag can own
  the pointer even when the protocol-level `grabbed` flag is false.

A missing value means no observation is available. Neither field names a
client or a surface. Both are hidden during lock. Unlocking does not
restore the previous gesture.

### Trusted panels and notifications

No panel or notification daemon starts by default. For Waybar and mako,
make `waybar`, `mako` and `yam` available on the login's trusted `PATH`.
Here is a minimal [login profile](#optional-wayland-login). In an existing
profile, add just the `shell` line under `[desktop]`.

```toml
version = 1

[desktop]
shell = [["waybar"], ["mako"]]
```

Use `autostart` for ordinary apps such as foot. Only `shell` gives each
program a private Wayland connection for layer-shell. **Trust the program
and its configuration**: it can draw over windows, reserve space and
request keyboard focus. Run it directly, without forwarding its private
socket to helpers. Public connections never get this access. Shell clients
cannot lock the session or capture the screen through this permission.
The [session lock](#session-lock) hides them and blocks their input.

Maximized windows leave room for panels. Fullscreen hides ordinary
top-layer panels on that display only.
Overlays such as notifications and panels with exclusive keyboard access
stay above fullscreen. Leaving fullscreen restores the panel and its
reserved space without restarting it.

`shell` takes up to eight literal argument lists, without variable or `~`
expansion. Prefer absolute executable paths. `autostart` and `shell` run
once when the desktop is ready. Programs are not restarted on exit or
reload. List changes apply next login; `shell = []` clears an included list.

Mako needs the same session bus as the apps sending notifications. The
login passes through `DBUS_SESSION_BUS_ADDRESS`; Yambaru does not start a
bus, change services or replace an existing notification daemon.

For a minimal Waybar configuration, use `waybar/config` under your XDG
config directory. The custom module runs `yam waybar`, which reads the
[same session socket](#run-a-session):

```json
{
  "modules-left": ["custom/yambaru"],
  "custom/yambaru": {
    "exec": "yam waybar",
    "return-type": "json"
  }
}
```

Leave out `interval`: the command emits changes without polling. It shows
the keyboard output's one-based workspace number and layout, with placement
count, minimized, pinned and sticky counts, urgency and tags in the tooltip
when available.
With default bindings,
**Super + Space** switches layouts, **Super + G** toggles grid, and
**Super + Page Up / Page Down** switches workspaces. To pin a connector,
use e.g. `yam waybar --output eDP-1`. A missing, ambiguous or not yet
displayed output clears the module. Disconnect clears it and ends the
command; restart it to reconnect.

### Standard workspace lists

A panel started via `desktop.shell` can also use `ext-workspace-v1`.
For example, add `"ext/workspaces"` to `modules-left` in Waybar and set
`"ext/workspaces": {"disable-scroll": true}`. This module is read-only.
Switch with **Super + Page Up / Page Down**.

Each output has its own numbered list, including the empty last workspace.
The active marker follows presentation, not a requested switch. An urgent
window marks its workspaces for attention. Locking or leaving the seat
withdraws the lists. Ordinary application connections cannot read them.
Use `yam waybar` or `yam desktop --watch` for layouts, tags and placements.

## Build and check

Use x86_64 Linux with Nix and the `nix-command` and `flakes` experimental
features enabled. Run these commands from the checkout root. No global Rust or
libinput installation is needed.

The shell includes `rust-analyzer` and matching standard library sources.
From the checkout root, omp starts the server through `nix develop` even
when launched outside the shell. In an existing session, use `lsp reload --file '*'`
to pick up the project configuration.

```sh
nix develop -c cargo xtask verify
nix build
./result/bin/yambaru --probe
nix flake check -L
```

Run the opt-in desktop and input checks separately:

```sh
nix develop -c cargo xtask navigation
nix develop -c cargo xtask desktop
nix develop -c cargo xtask layer
nix develop -c cargo xtask cast
nix build -L .#checks.x86_64-linux.yambaru-session
nix build -L .#checks.x86_64-linux.yambaru-session-vm
nix build -L .#checks.x86_64-linux.yambaru-apps-vm
nix build -L .#checks.x86_64-linux.yambaru-lock-vm
nix build -L .#checks.x86_64-linux.yambaru-sleep-vm
nix build -L .#checks.x86_64-linux.yambaru-shell-vm
nix build -L .#checks.x86_64-linux.yambaru-accessibility-vm
nix build -L .#checks.x86_64-linux.yambaru-x11-vm
nix build -L .#checks.x86_64-linux.yambaru-x11-mixed-vm
nix build -L .#checks.x86_64-linux.yambaru-x11-drag-vm
nix build -L .#checks.x86_64-linux.yambaru-x11-to-wayland-vm
nix build -L .#checks.x86_64-linux.yambaru-cast-vm
nix build -L .#checks.x86_64-linux.yambaru-window-cast-vm
nix build -L .#checks.x86_64-linux.yambaru-output-cast-vm
nix build -L .#checks.x86_64-linux.yambaru-browser-cast-vm
nix build -L .#checks.x86_64-linux.yambaru-assist-vm
nix build -L .#checks.x86_64-linux.yambaru-shortcuts-vm
nix build -L .#checks.x86_64-linux.yambaru-portal-services-vm
nix build -L .#checks.x86_64-linux.yambaru-navigation-vm
nix build -L .#checks.x86_64-linux.yambaru-devices-vm
nix build -L .#checks.x86_64-linux.yambaru-desktop-vm
```

`navigation` runs headless XDG clients, including tests for per-window
keyboard layouts, repeat, shortcut inhibition and text composition. The
`desktop` check covers focused copy and paste, private clipboard management,
lock and display loss, and client-side window decorations. Use `layer`
for headless shell access and work area checks.
`yambaru-session` checks module options and the session entry;
`yambaru-session-vm` runs that entry with and without a profile. Use
`yambaru-apps-vm` to test copying from Firefox to foot across workspaces
and compare the two status streams, not the panel. Use `yambaru-lock-vm`
for manual and idle locking, console switching while locked, output
reconnection, locker restart and PAM unlock in a disposable guest. Its
AT-SPI observer checks that locking removes the provider and unlocking
restores it. `yambaru-sleep-vm` checks logind's sleep
delay inhibitor, session lock requests and direct `yam lock` receipts,
not suspend, wake or authentication. Use `yambaru-shell-vm` to exercise Waybar
layout updates, panel space and dismissing a mako notification.
`yambaru-accessibility-vm` listens for desktop announcements over a real
AT-SPI bus without requiring audio or a physical display. Use
`yambaru-x11-vm` for rootless X11 applications alongside native Wayland
clients. `yambaru-x11-mixed-vm` follows one X11 window from a 125% display
to a 100% display and back across unplug and reconnect. It checks output
pixels, click coordinates and typing. `yambaru-x11-drag-vm` and
`yambaru-x11-to-wayland-vm` use real GTK applications to check file drops
in each direction, cancellation and X server loss.
Use `cargo xtask cast` for headless capture permissions. The installed
`yambaru-cast-vm` and `yambaru-window-cast-vm` guests check portal
approval, PipeWire video, excluded pixels and revocation. The two-head
`yambaru-output-cast-vm` checks monitor changes on the same stream.
`yambaru-browser-cast-vm` uses Firefox's normal permission prompt and
checks the video seen by a local page when you switch windows or stop.
`yambaru-assist-vm` checks the approval chord, private registry, wrong-window
refusal, local takeover, permission withdrawal and lock. Its helper only
inspects the registry. The headless check exercises delivery and balanced
releases on separate client connections.
`yambaru-shortcuts-vm` checks background actions without screen sharing,
including revocation while a key is held. `yambaru-portal-services-vm`
checks independent service recovery and logout with both features enabled.
VM checks need KVM.
The navigation guest exercises four-finger switching
and three-finger drag. The devices guest checks held keys across reload and
unplug, pointer settings, typing suppression, lid and tablet switches,
and [drawing tablet](#drawing-tablets) strokes and unplug.
The desktop guest runs the normal package with `--native --desktop`.
All use VKMS and virtual input devices, not the host seat. Only the private
lab socket gives the test input method access to the focused editor.

Run `cargo xtask verify` for the combined checks below. It includes the
native input VM and needs a Linux KVM builder. Run `cargo xtask <command>`
to check one area without first running unrelated suites:

| Command | Coverage |
|---|---|
| `rust` | Formatting, Clippy, locked workspace tests, the host probe and two matching runs of `tests/traces/pad.trace` |
| `headless` | Two Wayland clients, seat input, IPC, two foot terminals under a private Weston Pixman host and the supported WLCS cases |
| `input` | Interactive moves between isolated Wayland clients, including invalid press serials |
| `workspaces` | Workspace policy, placement and mixed-scale XDG clients |
| `render` | Offscreen composition, delayed DMA-BUF producers and DRM flips on two virtual displays |
| `color` | Vulkan output against a CPU reference, tagged Wayland surfaces and protected SDR export |

The first four commands need no VM. The renderer and color checks use
software Vulkan. VKMS exercises HDR fallback across replug, not physical
HDR signaling. For the sandboxed desktop checks use
`nix build -L .#checks.x86_64-linux.yambaru-headless`.

The package checks its loaded libinput path and keyboard reset support without
the development environment. Only Yambaru, its development shell and tests use
the [three-finger drag change](https://github.com/George-Miao/nix-config/blob/main/unit/sys/niri/macbook-touchpad.patch#L1-L15)
and [keyboard and touchscreen reset detection](nix/patches/libinput-key-reset.patch).
Acceleration stays in Rust.

`nix flake check` also boots NixOS guests. Use a Linux builder with KVM access
and the `kvm` and `nixos-test` system features. To run just the input and VKMS check:

```sh
nix build -L .#checks.x86_64-linux.yambaru-vm
```

The guest checks VKMS and creates a keyboard, mouse and Type B touchpad using
uinput. It compares stock and patched libinput, then runs Yambaru as an
unprivileged tty user. It checks page flips, text selection, file URI transfer
between two clients, cancellation on device removal and seat reactivation.
It switches away with **Ctrl+Alt+F2**, then checks that input works again
after returning to the original console.
The guest needs no host input devices or GPU. A host probe
that reports `pending` for a missing display or inaccessible input node is not
evidence of support or failure. Run the probe in the target session for native
results. The shell makes Mesa Lavapipe available alongside native Vulkan drivers;
set `VK_DRIVER_FILES` to select a specific ICD.

To test either native operator without switching the host VT, run the
corresponding guest:

```sh
nix build -L .#checks.x86_64-linux.yambaru-native-trial
nix build -L .#checks.x86_64-linux.yambaru-native-smoke
```

The [manual trial](#manual-desktop-trial-linux) guest checks that waiting
and cancellation leave the original login untouched. It selects the spare
VT in the guest and checks the wallpaper and bar on VKMS. It verifies
return to the same login after cancellation during entry, keyboard exit,
a crash, a stopped compositor, the active time limit, display unplug and
loss of the only full keyboard. The guest also selects a third VT and
checks that it stays active.
The smoke guest exercises [ordinary, desktop and cadence trials](#optional-native-smoke-test-linux)
with VKMS. A virtual touchpad covers input checks. It checks that `verify` returns to the
same Wayland login after each trial. This does not qualify a physical
display or touchpad.

### Workspace lab controls

The [desktop](#desktop-quickstart) and the private
[navigation checks](#build-and-check) share these controls.

Yambaru adds no automatic status UI. The [FPS counter](#frame-rate) is
opt-in. Configuration errors remain visible. Workspace numbers, tags and
control status are not stamped on windows. Use
[`yam desktop` or a panel](#desktop-status-and-waybar) for workspace and
attention status. Only the controlling view of a window accepts input.

- **Super + O** opens the overview. The arrow beside each scrolling
  workspace shows its pan direction. Cards always run from top to bottom.
  Press **Up / Down** or scroll with two fingers to browse. **Enter**
  confirms the highlighted card. Click another card or type its displayed
  number on the number row or keypad to jump directly to it. For example,
  press **1** then **0** for workspace 10. Only visible numbers work.
  The numbers stay with their workspaces as you browse. If the workspace
  list changes, the overview closes rather than reassigning a number.
  **Escape** cancels. The app and input method do not receive these keys.
  Type the whole number on one keyboard. If a panel covers a number or
  the cards are too small to label, use the arrows and **Enter** instead.
  `yam snapshot` reports `workspace.overview_number` only when numbers
  are visible. It identifies the highlighted card on that output.
- On a [touchscreen](#touchscreen-mapping), tap a card to open it. Slide
  two fingers up to browse later workspaces or down to go back. Lifting
  your fingers after browsing does not select a workspace. To rearrange
  tiles, drag one window onto the edge of another in the same card. The
  overview stays open. Use **Super + primary drag** on the desktop to move
  a window to a different workspace.
- Swipe with four fingers along the strip to pan, or across it to switch
  workspaces. In scrolling columns, swipe up for the next workspace. In a
  vertical strip, swipe left instead. Release to commit the preview.
- **Super + arrow** focuses the neighboring window, scrolling it into view
  if needed.
- **Super + primary drag** moves a window. Drop it on another workspace's
  drop target to change its home.
- **Shift + Super + primary drag** shares a window without changing its
  home. Drop it on a [tag the destination workspace subscribes to](#window-tags).
- **Super + secondary drag** resizes from the nearest adjustable edge or
  divider. To resize a column, hold **Super** and double-click the secondary
  button within 12 logical pixels of a tile edge. The left or right edge
  toggles full width and restores the previous width. The top or bottom edge
  restores automatic row heights. In a vertical strip, swap those axes.
  Without **Super**, the application still receives both clicks.
- **Super + middle drag** pans along the strip. When moving a tile, hold
  it near the leading or trailing edge to scroll the destination.

During Move or Share, use the wheel over the destination shelf to page
through extra workspaces or tags. A red border marks an invalid target.
Release the button that started the drag to apply a valid preview, or press
**Escape** to cancel.

Press **Super + Escape** with no other modifiers to release a locked or
confined pointer. The app cannot grab the pointer again on that surface
until the pointer leaves and returns. If the app inhibits shortcuts, the
same chord restores them until keyboard focus changes.

### Window scene lab

Run `nix develop -c cargo xtask navigation` for headless window motion and
input. The [color checks](#color-qualification) cover software Vulkan:
`yambaru-color` runs pixel comparisons and Wayland clients; `yambaru-export`
checks hook reloads against SDR exports in a VKMS guest. These are software
checks, not physical display tests.

On the [desktop](#desktop-quickstart), use `--config FILE` without
any lab variables. The following options are **only** for `test-input`
guests running `yambaru --native --drm-driver vkms --config FILE`. Choose
one in the guest:

- `YAMBARU_WORKSPACES_VKMS=1` uses Pixman for style and motion, without hooks.
- `YAMBARU_RENDER_VKMS=1` with `[scene.window]` at startup selects Vulkan
  workspaces and permits a [window hook](#window-hook). Without the table
  it starts the original renderer; a reload cannot switch it to workspaces.

Enable window motion by adding `[scene.window]` to a version 1 profile.
Omit the duration keys to use the [niri-style curves](docs/references/Compositor-Motion.md).
The commented values below show how to override individual transitions:

```toml
version = 1

[scene.window]
radius = 12
ring = 2
shadow = 12
# hook = "/absolute/path/to/window.wgsl"

[scene.window.motion]
reduced = false
# open_ms = 160
# move_ms = 180
# resize_ms = 200
# close_ms = 140
# settle_ms = 280
```

`radius`, `ring` width and `shadow` reach are whole logical pixels (0 to
255). Other `[scene.window]` amounts are in 255ths: `opacity` defaults to
255 (1 to 255); `inactive_dim`, `preview_dim`, `backdrop_dim` and
`shadow_alpha` default to 36, 64, 0 and 96 respectively (0 to 255).
Rings distinguish active, inactive, urgent and preview windows. Input
follows the displayed window, not its destination, shadow or clipped corners.
A closing image cannot take input.

Windows move, resize and restore with a spring that settles without overshoot
(about 326 ms from rest). Workspace switches use a faster spring (about 291 ms).
Opening and closing take 150 ms, with exponential and quadratic fades respectively.
To override one transition, set its duration in whole milliseconds from 0 to
2000. An explicit value uses the timed curve; zero skips that transition.
`Super+F` and an application's fullscreen request show the new layout at its
full size on the first frame that carries it. If the app is slow to resize,
only the old image grows while you wait. A different aspect ratio is centered
without stretching the new image. Restore animates from the last displayed
edges. `resize_ms` sets a custom restore duration.
Workspace shortcuts slide both pages together (override with `move_ms`). The next page
enters from below, or from the right in a vertical layout. Reverse a switch
and both pages continue from the last displayed position. Direct drags and
swipes follow your input; `settle_ms` controls the return or landing.
`reduced = true` skips all transitions but still checks the duration limits.

Replace the config or guest hook and send `kill -HUP "$pid"` to the daemon.
Omitted fields take defaults. Removing `[scene.window]` and its subtables
clears the profile without leaving workspaces. Keep the [output settings
and protected IDs](#output-color-and-protected-windows) unchanged in the
lab. A rejected reload keeps the previous shader, style and input settings
together.

#### Application appearance

On the desktop or in the window scene lab, override the look of a
particular app without changing its [initial placement](#initial-window-placement):

```toml
version = 1

[scene.window]
radius = 12
ring = 2

[[scene.window.rules]]
app_id = "org.example.Terminal"
radius = 0
opacity = 238
```

The terminal keeps the two-pixel ring. Each rule inherits unspecified
fields from `[scene.window]`. Set at least one of `radius`, `ring`, `shadow`,
`opacity`, `inactive_dim`, `preview_dim`, `backdrop_dim` or `shadow_alpha`
using the same ranges as above. Motion, hooks and callback limits are
separate settings. Home Manager accepts the same list under
`wayland.windowManager.yambaru.settings.scene.window.rules`.

Use up to 64 distinct, case-sensitive app IDs (1 to 255 UTF-8 bytes, no
control characters or surrounding whitespace). These IDs come from the
client, not a trusted identity service. A new ID takes effect when its
window commit applies. [Reloading](#reload-desktop-settings) updates open
windows and their previews without moving or refocusing them. Pointer input
follows the displayed corners. A later list replaces an included list;
`rules = []` under `[scene.window]` clears it. Invalid rules reject the
entire update.

#### Hidden window callbacks

By default hidden windows get no background frame callbacks. To let a game
keep ticking offscreen, add this table to the desktop or guest profile:

```toml
[scene.window.background_fps]
"org.example.Game" = 5
```

Quote the exact, case-sensitive XDG app ID. Use up to 64 IDs, each 1 to 255
UTF-8 bytes without control characters or surrounding whitespace. Rates must
be integers from 1 to 30. A successful reload replaces all rules; omit the
table or leave it empty to disable them. Zero rejects the whole reload.

Here each mapped, independent game window can receive pending frame callbacks
once every 200 ms while fully hidden, with no catch-up after delays. Views
on multiple workspaces share one timer. Visible windows, swipe and overview
previews, popups and transient dialogs do not get these extra callbacks.
They pause when no output is active. A callback neither presents a frame
nor changes the display refresh rate.

#### Window hook

This guest-only `hook` is separate from `scene.effect`. Use an absolute
path to a regular UTF-8 WGSL file of at most 16 KiB with one function.
For example, fade in the color of opening windows:

```wgsl
fn window(pixel: vec4f, uv: vec2f, event: u32, progress: f32, seconds: f32,
          extent: vec2f, scale: f32, white: f32) -> vec3f {
    return pixel.rgb * select(1.0, progress, event == 1u);
}
```

Events are open `1`, resize `2` and close `3`, with linear progress from 0
to 1 and elapsed seconds. At rest, during moves and while settling, event
`0` (stable) uses progress 1 and seconds 0. It does not request redraws.
`uv` is normalized within the window, `extent` its unclipped logical size
and `scale` the number of physical pixels per logical pixel.

The hook sees one premultiplied linear BT.2020 pixel. Return premultiplied
RGB only; alpha and clipping remain with Yambaru. RGB and reference `white`
use 100-nit units. An optional second argument `backdrop: vec4f` before
`uv` supplies the permitted layers behind that same pixel. No other samples
or extra drawing are allowed. Use straight-line scalar and vector math
(up to 256 Naga expressions), without branches, loops, derivatives, globals
or helper functions.

The hook applies to a window and its subsurfaces, not separate popups,
drag previews, overview thumbnails or labels. A [one-shot SDR export](#one-shot-sdr-export)
rechecks permission for the last displayed scene. It omits the lab controls
and hides private content, previews and closing images before sampling.

### Input settings in the devices guest

The guest tests this keyboard section in its version 1 configuration.
Releasing **F** (evdev code 33) switches layouts instead of typing a letter.
This test binding replaces the default overview and focus shortcuts.

```toml
[keyboard]
layouts = ["us", "de"]
repeat_delay_ms = 350
repeat_rate_hz = 31
[[keyboard.bindings]]
code = 33
trigger = "release"
action = "next-layout"
```

Unplugging a keyboard with **F** held must not switch layouts. Linux can
release keys before reporting the disconnect. The Nix build recognizes
short reset reports, forwards the releases owed to applications and cancels
the shortcut without using its cooldown. Check `libinput.keyboard_reset`
in `yambaru --probe`. With stock libinput or a batch of eight or more releases,
Yambaru still checks the original keyboard and focus but cannot distinguish
a reset from an ordinary buffer flush before the device hangs up.

Layout memory defaults to `global`. With `memory = "per-window"` under
`[keyboard]`, each window remembers its layout. The guest also checks
`natural_scroll` and `left_handed` for mice and `disable_while_typing`
and `natural_scroll` for touchpads. In `yam snapshot`, an `effective`
value of `null` means unavailable, not `false`.

### Workspace lab labels

The Nix package, development shell and test guests supply a pinned glyph
atlas. For `--desktop` or workspace tests on Linux without Nix, use a C
compiler, `pkg-config`, FreeType development headers and
DejaVu Sans Mono 2.37. Set `font` to the path of `DejaVuSansMono.ttf`:

```sh
mkdir -p target
cc -std=c11 nix/label-atlas.c -o target/label-atlas $(pkg-config --cflags --libs freetype2)
target/label-atlas "$font" > target/yambaru-labels
export YAMBARU_LABEL_ATLAS="$PWD/target/yambaru-labels"
cargo xtask navigation
```

Keep the file, which includes the font license, available when starting a
workspace session. If Cargo built the library without `YAMBARU_LABEL_ATLAS`,
set it before starting the desktop or lab. A missing or invalid atlas
prevents either from starting. For the default desktop shortcut, make sure
`foot` is on `PATH`.

## Run a session

Use a private `XDG_RUNTIME_DIR` owned by your user with mode `0700`. To run
inside an existing Wayland session, leave the parent `WAYLAND_DISPLAY` set
for Yambaru and set the child display only for clients:

```sh
./result/bin/yambaru --nested --socket yambaru-0
```

From another terminal in the same environment:

```sh
nix develop -c env WAYLAND_DISPLAY=yambaru-0 foot &
./result/bin/yam version
./result/bin/yam snapshot
./result/bin/yam test-action
./result/bin/yam subscribe
```

Use `--headless` instead of `--nested` for virtual outputs with no parent.
Both accept `--socket NAME` (default `yambaru-0`, letters, digits, `_` or `-`)
and `--driver auto|io-uring|polling`. The startup line reports the selected
driver. Auto can fall back to polling; a forced driver fails if unavailable.
Stop with Ctrl-C or SIGTERM. No synthetic input command is exposed.

`yam` prints JSON. Subscribe starts with a snapshot, followed by ordered changes
or a fresh snapshot if the reader falls behind. Press F12 in the nested session
or run `yam test-action` to increment the same counter. Use
`yam test-action --expected-revision N` to reject a stale action without
changing the revision.

IPC uses `$XDG_RUNTIME_DIR/yambaru.sock`. To run a second instance, choose a
different Wayland name and export `YAMBARU_SOCKET` as a separate absolute path
in a private directory for both Yambaru and its `yam` clients. Existing endpoints
are not replaced.

### Private virtual displays

For one workspace with no physical or parent display, pass
`--headless --virtual-output WIDTHxHEIGHT@HZ`. Plain `--headless` still
creates the two fixture outputs. Each private session advertises one
`Yambaru-0` at scale 1 and paces client frames at the requested refresh.
Use 64 to 8192 pixels per side, up to 16,777,216 pixels total, and 1 to
240 Hz with up to three decimal places.

Use a separate mode 0700 runtime for each instance. In one terminal:

```sh
runtime=$(mktemp -d)
printf 'Private runtime: %s\n' "$runtime"
XDG_RUNTIME_DIR="$runtime" env -u YAMBARU_SOCKET \
  ./result/bin/yambaru --headless --virtual-output 1600x900@59.94 \
  --virtual-capture &
display_pid=$!
```

After `WAYLAND_DISPLAY=yambaru-0` appears, run a Wayland client with
`XDG_RUNTIME_DIR="$runtime" WAYLAND_DISPLAY=yambaru-0` and without an
inherited `WAYLAND_SOCKET`. No input is taken from the current seat.

**Capture is off by default.** The example opts in with `--virtual-capture`.
Once the client has painted, `kill -USR1 "$display_pid"` requests one
cursorless PNG of that workspace. Yambaru prints the saved path on stderr.
The file is private to your user in the instance's runtime directory.
Anyone allowed to signal this process can request a still. This does not
expose stream or screenshot protocols to Wayland clients. A private runtime
separates endpoints, not processes running as the same user.

Stop the instance with `kill -TERM "$display_pid"` and `wait "$display_pid"`.
Keep any wanted PNGs before removing the temporary directory.

## Native input and display

The instructions below use the basic `--native` session, not the
[desktop](#desktop-quickstart). Only `--native` takes
control of a seat. Use a spare active tty as an unprivileged user with
libseat access (the guest uses logind), a connected DRM display and a private
`XDG_RUNTIME_DIR`. Do not take over a seat running an existing desktop.
Native output defaults to SDR. Yambaru selects a Vulkan device matching the DRM
display when available. The regular VKMS input guest uses software composition
without requiring a matching Vulkan device.

Before starting, open a second terminal as the same user, for example over
SSH. Use the same checkout and `XDG_RUNTIME_DIR` in both terminals. Switching
away from the active tty suspends the seat. Run `nix build`, then save this
example as `$XDG_RUNTIME_DIR/pads.toml`:

```toml
version = 1

[touchpad]
tap = true
drag = true
speed = 0.1

[pads."Yambaru Touchpad"]
speed = 0.3
resolution_x = 42
```

From the active tty, start the compositor in the foreground:

```sh
sh -c 'echo $$ > "$XDG_RUNTIME_DIR/yambaru.pid"; exec ./result/bin/yambaru --native --socket yambaru-0 --config "$XDG_RUNTIME_DIR/pads.toml"'
```

Omit `--config` to use the default profile. The VKMS guest adds
`--drm-driver vkms` instead of automatic DRM selection. The `--driver`
options select the async runtime, not a DRM driver.

From the second terminal, check the live state and launch a Wayland client.
The display can stay blank until a client connects.

```sh
pid=$(cat "$XDG_RUNTIME_DIR/yambaru.pid")
./result/bin/yam snapshot
nix develop -c env WAYLAND_DISPLAY=yambaru-0 foot &
```

When finished, send `kill -TERM "$pid"` from that terminal and wait for the
first terminal to return to its prompt.

### Output color and protected windows

Use the same per-connector settings in a desktop login profile or a basic
native session. For example, to request HDR on one monitor and keep the
other in SDR, add this to the version 1 file:

```toml
[outputs."DP-1"]
mode = "auto"
white_nits = 203

[outputs."HDMI-A-1"]
mode = "sdr"

[scene]
private_apps = ["org.example.Vault"]
# effect = "/absolute/path/to/panel.wgsl"
```

Use the exact connector names from `yam snapshot`. `sdr` is the safe default.
`auto` and an explicit `hdr` request both require a capable display, Vulkan
renderer, 10-bit framebuffer and a successful KMS transition. Neither forces
PQ onto an unsupported display. `white_nits` sets SDR reference white
(default 203, whole nits from 1 to 9090). Keep white below the display peak
with room for highlights. Unknown or insufficient capabilities keep that
head in SDR, independently of its neighbors.

At login, each connector starts with a verified SDR frame. Yambaru reports
PQ only after a complete modeset passes testing, commits and passes readback.
The desktop waits for a settled display before launching startup apps. If
PQ fails, Yambaru renders fresh SDR and restores the connector settings.
Waking a locked monitor also requires a new verified cover.

To switch a running monitor, change `mode` or `white_nits` and [reload the
desktop profile](#reload-desktop-settings), or send SIGHUP to the native
session using that file. Keep scale, rotation and timing unchanged. A
normal switch keeps the output generation and window layout. If even the
SDR restore fails, Yambaru tries a new generation at the same timing. If
it cannot verify that recovery, the monitor stays offline until reconnect
or seat recovery. The last request waiting for a busy monitor wins. A
repeated reload with unchanged settings does not retry a rejected HDR
mode. To try again, switch to `sdr`, wait for it to settle, then request
`hdr` or `auto`.

[Desktop screenshots](#desktop-screenshots) and [screen sharing](#optional-screen-sharing)
stay in SDR on HDR displays. Each capture uses a separate render that
excludes protected content. Changing mode or reference white on a connected
monitor ends sharing and cancels pending captures there, even if the new
request also falls back to SDR. Start a new share after the display settles.

Read `native.outputs[].signal` in an explicit snapshot. `requested` is policy,
`target` is the next render encoding, and `presented` and `format` describe
a confirmed flip, not a pending submission. Wait for `settled = true`:
the previous frame can still be visible during activation or recovery.
While an old frame drains, `requested` and `sdr_white_nits` already show
new settings, but `target` and the fallback details can still refer to the
old one. Check the new `presented_frame` on that output.
Check `fallback_reason` and `errno` after a rejected request.
An `XR30` framebuffer and a `max bpc`
setting do not measure the link. `link_bpc` stays null without independent
evidence. If SDR restoration fails, do not treat the head as usable.

`private_apps` matches exact, case-sensitive Wayland app IDs, not window
titles. For [X11 applications](#optional-x11-applications) the packaged bridge
uses the class part of `WM_CLASS`, not the instance when both are present.
Clients supply these values; they are not proof of identity. Protected
windows and their transients are excluded from exports and their effect
inputs. Changing a window's ID to a protected one hides it immediately.
Pixels committed under a protected ID stay hidden until the client commits
a public ID on its main surface. A rejected buffer does not count. On the
desktop, that commit must also reach the display before capture can include
the window.

Only `--native --desktop` can reload `private_apps` with SIGHUP.
Leave `scene.effect` commented out in a desktop profile.
Set `private_apps = []` to clear protection by app ID. Protected ID
changes outside desktop mode still require a restart.

Changing the set of IDs stops [screen sharing](#optional-screen-sharing)
and cancels pending share requests and PNG exports. Sharing again requires
fresh approval. Yambaru cannot recall frames or files already delivered.
Reordering IDs or repeating them keeps the chooser open without approving
it and leaves an existing stream running. A rejected reload leaves the
previous policy and sharing approvals intact.

To try an animated panel over the middle of each output, set `scene.effect`
to the absolute path of [panel.wgsl](crates/yambaru-render/src/effects/panel.wgsl)
or your own regular UTF-8 WGSL file (up to 16 KiB). The hook takes a blurred
backdrop, time in seconds, progress and reference white. It returns a
premultiplied linear BT.2020 pixel, in units of 100 nits. It cannot choose
other samples. Send `kill -HUP "$pid"` after replacing the effect or config.
Remove `effect` and reload to turn the panel off. A rejected reload retains
the previous effect and touchpad settings together.

### One-shot SDR export

On a Vulkan session, append `--export-sdr DP-1` to the **native** launch
command to arm that connector. Arming does not create a file. From the
second terminal, with the PID of that session:

```sh
kill -USR1 "$pid"
```

Each accepted request exports one independently rendered sRGB PNG to a new
`$XDG_RUNTIME_DIR/yambaru-sdr-*.png` file (mode `0600`). Read the path or
failure in the compositor log. Wait for that result before sending another
signal. IPC cannot save a screenshot or read pixels unattended. Without the option, SIGUSR1 does
nothing. This signal cannot save an image on Pixman. For interactive use
on either renderer, see [desktop screenshots](#desktop-screenshots).

If a window whose pixels were included becomes protected or closes before
the file is saved, the export is cancelled. Changing its ID back cannot
restore that request. Send a new signal to capture the current, masked view.
A window already excluded from the image does not cancel the export.

The runtime directory must support unnamed temporary files. Missing
or replaced heads, write failures and unsupported sizes (over 8192 x 4320
pixels in total) cannot publish a partial image. Use only non-sensitive test
content and remove the image when finished.

### Touchscreen mapping

A native seat advertises `wl_touch` while a touchscreen is connected. With
one display an unassigned device maps to that display. With several displays,
map each device in the version 1 profile unless libinput already identifies
its output. Use the connector name from `yam snapshot`:

```toml
[touchscreens."USB Touch Panel"]
output = "DP-1"
```

The exact udev `ID_PATH` takes precedence over the exact device name, then
libinput's output assignment. A missing or ambiguous destination receives
no new contacts. A mapping change applies to new touches, not a finger
already down. Coordinates follow the panel's rotation and fractional scale.

On the desktop, the first contact focuses the touched window. Touching a non-controlling
copy gives it control without passing that tap to the app. Each contact
stays on its original surface, even across a window edge. Removing the
device or output, losing the target or locking cancels the affected touch
sequence. The packaged libinput treats a kernel button reset as a cancellation,
not a tap, including on single-touch and slotless multi-touch panels. Touch
does not move the mouse pointer or synthesize clicks.

### Drawing tablets

Yambaru sends pen, eraser and other tool input to apps that bind
`zwp_tablet_manager_v2`. Pen motion does not move the mouse, produce a
click or start a touchscreen contact. Pressure, distance, tilt, rotation,
slider and wheel data depend on the tool. Tablet pad buttons and rings are
not mapped.

Use one entry per device in the version 1 profile. Each entry takes either
an `output` connector from `yam snapshot` or a `target`, never both:

```toml
[tablets."Drawing Tablet"]
output = "DP-1"

[tablets."Travel Pen"]
target = "active-output"

[tablets."Desk Stylus"]
target = "focused-window"
```

An exact udev `ID_PATH` wins over an exact device name. With neither, Yambaru
uses libinput's output assignment or a single connected display. A missing
or ambiguous destination gets no input. `active-output` uses the display
with keyboard focus, not the mouse location. `focused-window` fits the pen
area to the visible content of that window, excluding slot padding.

Bring the pen into range to select the destination. A profile reload or an
additional display does not redirect a stroke. On a display, hovering can
cross between apps without moving keyboard focus. Pressing the tip on a
window can focus it. A held tip or side button keeps the original surface
until release. A mouse click pauses hover but interrupts a stroke, as does
moving outside the sensor. If a stroke is interrupted, its target disappears
or the session locks, lift the pen out of range and bring it back to resume.

### Touchpad settings

`drag` requests native three-finger drag independently of tapping. Neither
setting changes tap-drag or drag lock. Speed ranges from -1 to 1. The optional
`resolution_x` is positive counts per millimeter and applies to both axes.
Without an override the device supplies the resolution. A device matches
its exact udev `ID_PATH` first, then its exact name. Missing fields inherit
`[touchpad]`. `yam snapshot` reports connected heads in `native.outputs`,
requested and effective pad settings, calibration source, fallback reason and
seat counters. Match heads by generation, not array index. A reconnected head
gets a new generation, and its `presented_frame` stays null until a completed
flip. There are no active heads while the seat is suspended.

Replace the file atomically and send `kill -HUP "$pid"` from the second terminal.
A rejected update leaves the previous profile in place. The file must be a
regular file of at most 64 KiB. An active grab keeps its previous settings
until release or cancellation. Check the compositor log for acceptance or
rejection, then use another snapshot to check effective settings.

If a device disconnects before the compositor receives the release, the drag
is canceled without dropping. This includes releases queued with a disconnect.
A drop already received while the device was connected stays committed.

### Manual desktop trial (Linux)

Use `yambaru-native-trial` for an interactive desktop on **one spare VT**.
It never switches you **into** the trial. Starting it from your desktop
creates a waiting login, not a second foreground compositor. Your display
stays put until you select that VT. This is separate from the
[automatic smoke runner](#optional-native-smoke-test-linux) and does not
send commands to it.

The trial uses a **temporary home and runtime**. It does not inherit the
original session bus. Do not keep files or long-running processes in it.
It runs as your user, not in a security sandbox. It uses the default [window
motion](#window-scene-lab) and starts wpaperd and
Waybar with `yam waybar --output` pinned to the display, without opening
any application windows or changing your normal desktop. The trial has
no PAM locker. Do not leave it unattended.

Use one unlocked Wayland or X11 desktop for your user on `seat0` (`tty1`
to `tty12`), one connected physical display and a spare, **unused** VT.
Logind must allow VT switches (on minimal NixOS, set
`security.polkit.enable = true;`). You need
a private `XDG_RUNTIME_DIR` and Linux 5.11 or later with `CONFIG_PROC_CHILDREN`
(readable `/proc/thread-self/children`). Start with no background jobs in
that console. Note the original VT for recovery. On x86_64 Linux, build
the checkout as your regular user:

```sh
out=$(nix build --no-link --print-out-paths .#native-trial)
```

**To stay on your current desktop**, choose a free console in place of
`tty10` below. Do not reuse a getty, another login or an armed smoke VT.
Only the system service launch needs authorization. The login and all its
programs run as your user. If a smoke socket already exists, the launcher
requires a dedicated systemd session scope on cgroup v2.

```sh
if [ -x /usr/bin/systemd-run ]; then
  launcher=/usr/bin/systemd-run
else
  launcher=/run/current-system/sw/bin/systemd-run
fi
[ -x "$launcher" ] && [ -n "$out" ] && uid=$(id -u) && [ "$uid" -ne 0 ] &&
  sudo -- "$launcher" --unit=yambaru-native-trial --collect \
    --service-type=exec --uid="$uid" -p PAMName=login \
    --setenv=XDG_SESSION_TYPE=tty -p NoNewPrivileges=yes \
    -p TTYPath=/dev/tty10 -p TTYReset=yes -p StandardInput=tty \
    -p StandardOutput=journal -p StandardError=journal -p TimeoutStartSec=10s \
    "$out/bin/yambaru-native-trial" --scale 1.7 --duration 120
```

Check which login is waiting. The timeout bounds service startup only.
There is no idle timeout. No compositor starts while the original VT is
active. To cancel, confirm the UID, tty and command below and send this
specific process `SIGTERM` as your user.

```sh
pid=$(systemctl show yambaru-native-trial.service -p MainPID --value)
ps -p "$pid" -o uid,tty,args
journalctl -b --no-pager -o cat "_PID=$pid"
```

After `Waiting on tty10`, press **Ctrl+Alt+F10** when you want to enter.
**To leave, select the original VT** (for example, **Ctrl+Alt+F1** for
tty1) **or press Super+Shift+Q**. Either ends this disposable trial.
If you are still on the trial VT, the launcher asks logind to return
to your original login. It checks both login identities and the foreground
VT first. If it observes a switch away, it skips the request. This is
best effort: a simultaneous switch can race a request already sent to
logind. The launcher never unlocks a desktop.

Keep `--duration 120` for a first test. It ends the trial after two minutes
of running Yambaru, even if the keyboard stops working. Use a positive
number of seconds or omit the option for no time limit. Time spent waiting
to enter does not count.

The launcher also checks for a responsive `yam snapshot`, an active seat,
a confirmed frame and a keyboard that reports Ctrl, Alt and the function
key for the original VT on the same device. Media keys alone do not count.
`yam snapshot` reports these combinations in `native.keyboard.vt_keys`: bit
0 represents Ctrl+Alt+F1 and bit 11 represents Ctrl+Alt+F12. This checks
the device, not permission to switch. The launcher allows ten seconds at
startup and six seconds after a good response. An idle desktop does not
need to redraw.
A timeout, crash or disconnected display ends the trial. Allow a few more
seconds for cleanup and return. These safeguards need a working kernel
and logind. Keep a second login available for recovery. To try again,
start another trial.

**Without sudo**, log in on a spare console yourself as the same user.
Build there, then `exec "$out/bin/yambaru-native-trial" --scale 1.7`.
From a checkout, `exec python3 -I -B tests/host/trial.py --scale 1.7`
also works with Python 3.11+, `loginctl`, `yambaru`,
`yam`, `wpaperd`, `waybar` and `foot` on a trusted `PATH`.

- **Super+Return** opens foot. **Super+Q** closes the focused window.
- **Super+Space** toggles the layout. **Super+Shift+Space** toggles floating.
  **Super+F** toggles fullscreen. **Super+Left/Right** focuses a neighbor.
  **Super+Page Up/Page Down** changes workspaces.
- `--scale` defaults to 1 and accepts steps of 1/120 up to 3. Add
  `--show-fps` for the counter. `--vkms` is for the disposable guest only.

### Compare desktop motion

Use two isolated terminals and a local Firefox page. The procedure moves
columns in both directions, checks the new neighbors, focuses each side,
enters and leaves fullscreen, moves the browser to the next workspace, then
switches back and forth. Each action must change the output, reach the expected
focus and workspace, and settle. Fullscreen also requires an independent
browser state and viewport change. These are native scrolling layouts,
not identical pixel workloads. [Why these measurements](docs/references/Compositor-Motion.md).

From this checkout on x86_64 Linux with KVM, run the pinned guests serially:

```sh
out=$(nix build --impure --no-link --print-out-paths -f tests/profile --arg rounds 3)
column -ts $'\t' "$out/comparison.tsv"
```

This uses foot by default. For Tern, pass `--argstr tern /nix/store/...-tern-...`
with a package containing `libexec/tern/tern`. The fixture runs that binary
without an interactive installer. Guest boots have no external network.
Each run writes versions and raw per-action JSON. `--impure` lets
Nix include the local checkout, optional Tern store path and a fresh run ID.

`virtio-primary` samples changes of the primary framebuffer ID on a virtual
display. Yambaru uses Pixman there; niri and Hyprland use VirGL. The separate
`vkms-crc` control runs Yambaru on Lavapipe and counts changes in scanout
pixels. Do not compare those rates directly. The CPU column measures the
compositor process including its worker threads, not apps or QEMU. Neither
observation establishes hardware performance.

#### Foreground measurement on Linux

**This requires a VT switch.** First verify the [timed trial](#manual-desktop-trial-linux)
returns to a working desktop. Save your work and have a second login for
recovery. Use one physical display and a separate, unused text login on
`seat0`. Do not reuse an armed smoke login. Use the original desktop's exact
mode and scale. The foreground package runs all three sessions sequentially
as your user with separate homes, without sending keys to the system. It
never loads your regular browser or terminal profile. As with the trial,
this is not a security sandbox or a locked login.

```sh
out=$(nix build --impure --no-link --print-out-paths -f tests/profile \
  --arg foreground true --arg rounds 3)
```

Use the [manual trial launcher selection](#manual-desktop-trial-linux) to set
`launcher` to the system copy of `systemd-run`. Check `tty8` is free or
replace it with your chosen spare. Set the mode for your panel:

```sh
[ -x "$launcher" ] && [ -n "$out" ] && uid=$(id -u) && [ "$uid" -ne 0 ] &&
  sudo -- "$launcher" --unit=yambaru-native-profile --collect \
    --service-type=exec --uid="$uid" -p PAMName=login \
    --setenv=XDG_SESSION_TYPE=tty -p NoNewPrivileges=yes -p PrivateNetwork=yes \
    -p TTYPath=/dev/tty8 -p TTYReset=yes -p StandardInput=tty \
    -p StandardOutput=journal -p StandardError=journal -p TimeoutStartSec=10s \
    "$out/bin/yambaru-native-profile" --width 2880 --height 1920 --refresh-mhz 120000 --scale 1.7
```

After `Waiting on tty8`, press **Ctrl+Alt+F8** to begin. Starting the service
alone never activates a VT. Once active, each compositor has an 85-second
limit. Switching away ends the run. Otherwise the
supervisor requests a return to the original login after completion or
failure. Use `journalctl -b -u yambaru-native-profile` for the result directory
in your runtime folder. If the session messages are not in the unit journal,
look for `yambaru-profile-*` under `$XDG_RUNTIME_DIR`. Copy the reports before
logout. Run `python3 -I tests/profile/report.py /path/to/results` for the
same table as the guest run.

`native-primary` records primary framebuffer **state changes**, not confirmed
flips, distinct pixels or key-to-photon latency. Use the first observed change
and the span between first and last change separately. Timings cover command
delivery (including IPC on niri and Hyprland) and the CPU sample extends through
the quiet tail. Observations use monotonic time. Gaps are retained in the raw
trace. Affected intervals and unreliable spans are excluded. `first_n` and
`span_n` give the usable sample counts for the corresponding medians.
A single update has no rate. No test displays a diagnostic overlay.

### Optional native smoke test (Linux)

Unlike the [NixOS guest check](#build-and-check), a trial on your host
switches the active virtual terminal (VT). It requires Linux 5.3 or newer
for pidfds. Save your work, leave one display connected and note your
desktop's VT for recovery. Use a private machine with one local Wayland
or X11 desktop for your user on `seat0`.
Logind must allow the inactive local login to switch VTs. On minimal NixOS
systems, enable polkit (`security.polkit.enable = true;`) for this check.
The runner discovers that desktop, the spare login's VT, DRM driver and
display. While armed, other processes under your account can request a switch
through `$XDG_RUNTIME_DIR/yambaru-native-smoke.sock`. A locked, missing or
changed desktop blocks a trial. The runner never unlocks it or changes idle
policy. **There is no idle timeout.** Rebuilding or using a newer client
does not change an armed runner. **Do not probe an existing runner with
a trial command.** To change builds or modes, the operator at the machine
should deliberately `stop` the idle runner, wait for it to exit and arm
the approved build again.

Choose the trial **at `arm` time**:

- `arm` tests plain `yambaru --native`, as before.
- `arm --desktop` tests `yambaru --native --desktop`. Each trial uses a
  temporary home, private runtime and fresh profile with no keyboard
  bindings, startup apps, shell clients or idle lock. It starts only the
  compositor and a foot test window, not your configured login.
- Add `--require-pad` to either form to fail if no touchpad is found. For
  the Framework desktop trial use `arm --desktop --require-pad`.
- `arm --cadence` runs a [presentation rate trial](#native-presentation-rate)
  with a synthetic Wayland client and the FPS counter. Set `--scale` here,
  not on the requesting command. It defaults to 1 and accepts the same
  steps of 1/120 from 1 to 3 as the desktop. Do not combine this mode with
  `--desktop` or `--require-pad`.
- Reserve `--vkms` for the guest. Selecting virtual scanout does not
  isolate VT switches from the host.

**Without sudo**, log in on a spare VT as the same user. From the checkout
root choose one of these commands, appending the chosen flags after `arm`.
`exec` replaces the spare login shell. The runner returns you to your desktop.

```sh
# From source: Python 3.11+, yambaru, yam, foot, coreutils and systemd's
# loginctl on PATH, with systemd-logind and a working XDG_RUNTIME_DIR.
exec python3 -I -B tests/host/runner.py arm
```

```sh
# Alternatively, with Nix on x86_64 Linux:
out=$(nix build --print-out-paths .#native-smoke) &&
  printf 'Store path: %s\n' "$out" &&
  exec "$out/bin/yambaru-native-smoke" arm
```

**From the desktop instead**, you can authorize one transient login for
the Framework desktop trial. Use the approved checkout and only the trusted,
system-owned `systemd-run` at its absolute path. Replace `tty8` with an
unused VT. This starts the test as your user, not root. The timeout only
bounds login startup. On machines without a pad, omit only `--require-pad`.

```sh
if [ -x /usr/bin/systemd-run ]; then
  launcher=/usr/bin/systemd-run
else
  launcher=/run/current-system/sw/bin/systemd-run
fi
[ -x "$launcher" ] && uid=$(id -u) && [ "$uid" -ne 0 ] &&
  out=$(nix build --print-out-paths .#native-smoke) &&
  sudo -k -- "$launcher" \
    --unit=yambaru-native-smoke --collect --service-type=exec --uid="$uid" \
    -p PAMName=login --setenv=XDG_SESSION_TYPE=tty -p NoNewPrivileges=yes \
    -p TTYPath=/dev/tty8 -p TTYReset=yes -p StandardInput=tty \
    -p StandardOutput=journal -p StandardError=journal -p TimeoutStartSec=10s \
    "$out/bin/yambaru-native-smoke" arm --desktop --require-pad
```

Back on your active, unlocked desktop, **without sudo**, choose one
operation as the same user. Use the same source checkout or immutable Nix
build, not `./result`. If you armed from a spare VT, set `out` in this
shell to the exact store path printed there. Only `arm` accepts flags.

**For a desktop pair**, use only `desktop-verify`:

```sh
"${out:?Set out to the approved store path}/bin/yambaru-native-smoke" desktop-verify
# Or from source: python3 -I -B tests/host/runner.py desktop-verify
```

This requests two trials, not a mode change or status check. An idle
plain runner refuses with `desktop-verify requires arm --desktop`; an
older runner that lacks the command reports `invalid request`. Both fail
before switching VTs. There is no fallback. A busy runner cannot start
another trial.

**For plain and desktop modes**, `run` requests one trial and `verify` requests
two. Neither checks the mode. Do not substitute `verify` for a refused
desktop pair.

```sh
python3 -I -B tests/host/runner.py run
# Or with Nix: "$out/bin/yambaru-native-smoke" run
```

```sh
python3 -I -B tests/host/runner.py verify
# Or with Nix: "$out/bin/yambaru-native-smoke" verify
```

Both pair commands switch away from and back to your desktop **twice**
on success, without another login. The second trial starts only after the
first succeeds and the original desktop is active and unlocked again.
Only a successful pair prints both reports (`Trial 1/2` and `Trial 2/2`)
followed by `PASS two trials; desktop restored after each.` The runner
stays armed.

`desktop-verify` requires the exact line below once in **each** report.
A missing or duplicate line in the first trial prevents the second:

```text
PASS desktop: workspace and focused foot presented across reloads.
```

The desktop trial compares `yam desktop` with `yam snapshot`. It checks
five advancing SDR XR24 frames, an initially empty workspace and then one
visible foot window with keyboard focus on that same workspace and output.
Changes to keyboard repeat confirm both reloads even without a
touchpad. The pair summary alone does not identify the trial mode.
`desktop-verify` does not prove which release ran, that a pad was required
or present, or that the display was physical. Runners predating `verify`
reject it without switching VTs.

Each trial has its own 45-second limit, including cleanup and desktop return.
Plain and desktop trials check SDR page flips, a focused foot client and, when a touchpad is
detected, effective tap settings across on/off/on `SIGHUP` reloads. A missing
pad is reported as skipped unless required. The trial does not inject input
or test gestures. Physical desktop validation still requires a trial on
the target machine, separate from the
[manual pad checks](#physical-qualification-pending).
If a check times out, the report lists what was still pending, for example
`waiting for client focus` or `effective tap setting not yet applied`.
Use `stop` to disarm. If needed, switch back with Ctrl+Alt
and the function key for the original VT (for example, Ctrl+Alt+F2 for tty2).
For the transient login see `journalctl -u yambaru-native-smoke`.

#### Native presentation rate

Use the [spare login](#optional-native-smoke-test-linux) above with
`arm --cadence --scale 1.7` for the Framework, in place of
`arm --desktop --require-pad`. The packaged runner includes the client.
From source, put a release build of `yambaru-native-clients` on the
runner's `PATH` alongside `yambaru` and `yam`. On the original unlocked
desktop request one measurement:

```sh
"${out:?Set out to the approved store path}/bin/yambaru-native-smoke" cadence
# Or from source: python3 -I -B tests/host/runner.py cadence
```

The default measurement uses shared memory (`transport=shm`). To exercise
GPU-backed clients such as terminals, arm the spare login with
`arm --cadence --scale 1.7 --dmabuf /dev/dri/renderD128` instead. Choose the
render node for the connected panel, not a `card` device. The trial checks
the display card and render node before and after measurement, including
the card that presented the final frame. The measured buffers use GBM and
require explicit LINEAR XRGB8888 support on a physical Vulkan output.
A successful report says `transport=dmabuf`; there is no silent fallback
to SHM. This option cannot be combined with `--vkms`. Run `cadence` from
the original desktop as above. Changing the transport requires rearming.

Each request switches VTs once and returns automatically. It runs a native
desktop with a disposable profile, `show_fps = true`, no shortcuts and no
personal apps. Only `cadence` and `stop` work on this type of login. A
mismatched runner refuses the request without switching. To repeat, issue
`cadence` again after the previous report. Use `stop` to disarm.

The first line reports the output, scale, renderer and one compositor
counter sample after both workloads. The client stays mapped until the
host verifies focus and the final frame. If the live counter has expired,
the host requests one extra pair of flips outside the measured intervals.
Use the two **workload** rows for sustained rates. `small` changes a 16x32 buffer pixel region; `full` changes the
whole window. On Vulkan the client waits for both a frame callback and
`wp_presentation` feedback on each commit. The native Pixman path, including
VKMS, does not advertise that protocol. Its `wl_callback` timestamps come
from the confirmed flip and have millisecond precision. The runner rejects
a timing source that does not match the renderer.

After four warmups per case the client counts 16 to 48
consecutive presentation intervals. FPS uses their total duration;
`median_us` and `p99_us` describe intervals, and `missed` counts intervals
longer than 1.5 refresh periods. A pass means both workloads presented and
the login was restored, not that the panel rate was reached. This tests
client redraws, not physical pointer latency or an individual terminal.

### Physical qualification (pending)

On a Framework internal pad, keep `drag = true` and repeat with `tap = true`
and `tap = false`. Check the effective profile with `yam snapshot` after
each reload.

- Check fine pointing and drag from rest. With tapping enabled, check that
  a fast three-finger start moves on the first frame.
- Select text, move a tab and a title bar, and move a window with Super-drag.
- Drag a test file between two applications, continue with two fingers and
  lift. Require one drop, continuous motion, balanced presses and releases,
  and no workspace switch.

Record kernel, driver, device model, display mode, scale and signal depth.
The VKMS guest cannot qualify physical touchpad feel.

## Conformance scope

`tests/wlcs/run.sh` lists the required cases. The development shell and
headless check use WLCS 1.8.1 with [fixture corrections](nix/patches/wlcs-headless-fixtures.patch)
for XDG commit ordering, sibling stacking and truncating a test buffer in
release builds. In the comparison run, upstream WLCS passed 76 of the 108
selected cases. The corrected runner passed all 108. This is not a full or
unmodified WLCS pass. Installing Yambaru does not replace system WLCS.

## Offscreen renderer

```sh
nix build -L .#checks.x86_64-linux.yambaru-offscreen
```

This runs release tests in a private NixOS guest with pinned Lavapipe, Vulkan
synchronization validation and the guest's `/dev/udmabuf`. Tests compare
offscreen pixels, import real DMA-BUF allocations and exercise release ordering
across GPU reads and scanout leases. The log includes submission and GPU timing
percentiles. These are software renderer measurements, not physical display
timings or proof of native page flips.

To run the same suites locally, use `nix develop -c cargo xtask offscreen`.
This requires read/write access to `/dev/udmabuf`. Use the guest if this device
is unavailable; no host GPU or change to device permissions is required.

## Presentation and synchronization

```sh
nix build -L .#checks.x86_64-linux.yambaru-wire
nix build -L .#checks.x86_64-linux.yambaru-multihead
```

The wire guest runs a private Weston client check and two Yambaru clients
with controlled flip completions. It stalls one display, checks that the other
display, input and timers still progress, and delays a DMA-BUF producer with a
real VGEM fence. A separate steady workload runs without deliberate stalls,
using synthetic pointer input, a 128x128 SHM surface per head and controlled
flip completions. The log reports sample counts, missed deadlines and per-output
p50/p99 times in microseconds for input delay, CPU preparation, recording,
submission and GPU execution. These measurements include software Vulkan and
validation overhead. They are not physical input-to-display latency, and the
check does not enforce a timing budget.

The same `yambaru-wire` check runs `mixed_load` on two independently paced
virtual outputs: 640x480 at 120 Hz (100% scale, HDR10/PQ) and 960x720 at
60 Hz (150% scale, SDR). After four warmups it measures 100 synthetic input
rounds per output while scrolling, taking SDR captures of the HDR scene and
letting a slow IPC subscriber fall behind. Look for `mixed synthetic` in the
build log for each output's counts and timings, and `mixed workload` for
scrolls, captures, snapshots and deltas. The subscriber must recover with
a newer snapshot and receive the next change. These are Lavapipe measurements,
not physical refresh rates, HDR signaling or a required 2:1 frame ratio.

DMA-BUF clients can use implicit synchronization or supply an explicit
`sync_file` acquire fence through `zwp_linux_explicit_synchronization_v1`
version 1. The wire guest checks a fence from a separate allocation, so waiting
on the submitted buffer's implicit fence alone cannot satisfy the test.

The guest also exercises DRM timeline points on an independent virtual GPU.
This does not make it the renderer's device. The compositor withholds the
Wayland syncobj global unless the matching device supports timelines and
separately exported handles for the same timeline can be identified reliably.
The stock guest kernel does not provide that identity guarantee.

The multihead and export guests use the newer pinned kernel for configurable
VKMS. The multihead guest runs Lavapipe on two SDR heads, disconnects one,
and checks its replacement and the surviving head. The client compares
presentation times and sequences against DRM flip completions. The color samples
are from images submitted to KMS, not read back from a panel. This test does
not claim hardware timestamps, physical refresh timing or HDR support.
The [mirror](#presentation-mirrors) scenarios use both Pixman and Lavapipe.
They compare the two virtual CRTCs' checksums after verified flips, including
changes to color, privacy, pointer position, source connection and lock.
The [DRM leasing](#drm-leasing) scenario uses the second VKMS connector as a
headset. Only the test build can supply that non-desktop classification.
The kernel grants the lease and scans out the client's own framebuffer. The
guest switches its own VTs and checks lease loss, cleanup and a new frame on
the same desktop surface. It does not switch the host or qualify a physical
headset.

## Color qualification

```sh
nix build -L .#checks.x86_64-linux.yambaru-color
nix build -L .#checks.x86_64-linux.yambaru-export
```

These checks use pinned Lavapipe and Vulkan validation. Only the test build
can pair a virtual DRM display with an unrelated software Vulkan device.
The export guest runs the actual daemon, presents private and public windows,
checks exported pixels and exercises failed requests. It also drives the same
`yambaru-patches` client used below. This client runs from the checkout, not
from the installed daemon package. During the mixed scene, the guest changes
only reference white from 203 to 400 nits and back without asking either
client to redraw. Expect the editor to stay at the same relative white in
SDR capture while the 100-nit video patch changes from about 179 to 131 and
back. The dual-output check uses a simulated PQ target, not an HDR link.

### Physical HDR and mixed displays (pending)

Use an authorized, otherwise empty native session on a system with a
measurable HDR link. Use only the intended display controller.
Start with one PQ display at scale 1 and at least 640 x 480. Use its actual
connector in the [output settings](#output-color-and-protected-windows).
Request `hdr` with 203 nits reference white. Leave `scene.effect` off and
`private_apps` empty for the first run. For example, save `session.toml`
with the following settings, replacing `DP-1` in both places as needed:

```toml
version = 1

[outputs."DP-1"]
mode = "hdr"
white_nits = 203
```

On the active tty, start a new foreground session. `exec` preserves the PID
in its private IPC socket name:

```sh
nix build
sh -c 'export YAMBARU_SOCKET="$XDG_RUNTIME_DIR/yambaru-hdr-$$.sock"
  echo "$YAMBARU_SOCKET"
  exec ./result/bin/yambaru --native \
  --socket yambaru-0 --config "$PWD/session.toml" \
  --export-sdr DP-1'
```

Wait for `WAYLAND_DISPLAY=yambaru-0` from this process. In a separate
control terminal with the same `XDG_RUNTIME_DIR`, paste the full socket
path printed by this launch:

```sh
printf 'HDR session socket: '
read -r YAMBARU_SOCKET
export YAMBARU_SOCKET
./result/bin/yam snapshot
```

Continue only while that foreground process is running and the snapshot
shows the intended active seat and connector. Repeat the socket handoff after
every restart.

The driver filter is not a device selector. Record the card, monitor model,
EDID, connector, mode, refresh and analyzer settings. From another terminal
on the same host as the same user, without switching VTs, run:

```sh
nix develop -c cargo run --locked -p yambaru-render-tests --bin yambaru-patches -- \
  --socket "$XDG_RUNTIME_DIR/yambaru-0"
```

Keep other clients closed. The session places one untagged editor on each
output, then one tagged PQ window beside each editor. Move the cursor away
from the top row of patches. Coordinates below are output-local pixels from
the top left, at scale 1.

1. Wait for `READY editor`. Sample the white editor at `(64, 48)`.
2. Type `show` and press Enter. At `READY mixed`, measure the same editor
   and read the eight neutral patches at `y = 48`, from `x = 136` through
   `248` in steps of 16. Their input codes are 0, 520, 594, 616, 636, 668,
   712 and 769 (about 0, 100, 203, 250, 300, 400, 600 and 1000 nits).
   Check distinct highlights below the reported peak. In the control terminal
   request a [one-shot SDR export](#one-shot-sdr-export). This checks both
   socket peers and signals only the original process via a Linux pidfd:

   ```sh
   nix shell --inputs-from . nixpkgs#python3 -c python3 -I - <<'PY'
   import os, re, signal, socket, struct
   from pathlib import Path

   root = Path(os.environ["XDG_RUNTIME_DIR"])
   ipc = Path(os.environ["YAMBARU_SOCKET"])
   match = re.fullmatch(r"yambaru-hdr-([1-9][0-9]*)\.sock", ipc.name)
   if not match or not root.is_absolute() or ipc.parent != root:
       raise SystemExit("Expected this launch's HDR session socket")
   pid = int(match[1])
   fd = os.pidfd_open(pid)
   for path in (ipc, root / "yambaru-0"):
       with socket.socket(socket.AF_UNIX) as peer:
           peer.connect(str(path))
           cred = peer.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
           if struct.unpack("iII", cred)[:2] != (pid, os.geteuid()):
               raise SystemExit("Wrong session; no signal sent")
   signal.pidfd_send_signal(fd, signal.SIGUSR1)
   PY
   ```

   Compare the independent SDR rendering. A PNG is not a link measurement.
3. Type `hide`. At `READY editor`, remeasure the white patch. With the same
   output transform throughout, require stability within one output code
   across the three readings. Type `quit` and wait for `CLOSED`.

Bracket each reading with `./result/bin/yam snapshot` from a separate shell.
Use the [offline checker](#checking-recorded-link-readings) for the file
names and measurement format. Save the snapshots and analyzer trace together. Check the same connector,
generation, confirmed encoding and timing before and after. Record the
presented frame IDs, white, peak and format. Client readiness alone does
not establish HDR. Require confirmed PQ and XR30 on the HDR head and
independently verify **active** RGB at 10 or more bits per component,
BT.2020 RGB, ST 2084 EOTF and static metadata type 1 with an inline DP or
HDMI analyzer at that timing.

Repeat with a second display configured for `sdr`, checking both displays
and the SDR export. Change only the HDR connector to `sdr`, reload, and
require a fresh verified SDR frame. Restore `hdr` and verify the new signal
and independent link readings again. The other display must remain usable.
Try `panel.wgsl` separately to check the animated panel
without changing the baseline. Restart the client after a topology change
or VT switch. Repeat after replug and seat resume. With an SDR-only sink on
the HDR-requesting connector, check the specific fallback, confirmed SDR,
default colorimetry, no HDR metadata and continued operation of the other
head. A parked head or lost signal is not a successful fallback. No physical
link or panel measurement is implied by the software checks.

### Checking recorded link readings

Use a fresh private directory for each run, first HDR alone, then HDR with
one SDR peer. Set `run=$(mktemp -d "$HOME/yambaru-color.XXXXXXXX")` in the
control terminal and keep the original analyzer trace there. The checker
reads files only. It cannot authenticate the trace, measure a panel, prove recovery or
replace the physical checks above.

For each reading, save a `yam snapshot` immediately before and after it.
Use `editor` for the initial white patch, `mixed` after `show`, and
`restored` after `hide`. For example, after `READY mixed`:

```sh
umask 077
./result/bin/yam snapshot > "$run/mixed-before.json"
# Measure both displays without moving the pointer or changing the scene.
./result/bin/yam snapshot > "$run/mixed-after.json"
```

Keep the same link settings throughout. In `$run/readings.toml` add a
`[hdr]` table and, for a second display, a `[sdr]` table. Transcribe these
fields from the analyzer for each connector, not from KMS capabilities:

| Field | Recorded value |
|---|---|
| `connector`, `timing` | Connector name as a string and `[width, height, refresh_mHz]` matching the measured mode |
| `encoding`, `range`, `bpc` | `"rgb"`, `"full"` or `"limited"`, and measured bits per component as an integer |
| `colorimetry`, `eotf`, `metadata` | HDR: `"bt2020-rgb"`, `"st2084"`, `"type1"`. SDR: `"default"`, `"sdr"`, `"none"` |
| `white` | Three integer `[R, G, B]` triplets in `editor`, `mixed`, `restored` order, as an array |
| `ramp` | Eight integer `[R, G, B]` triplets in one array, left to right in `mixed` |

Use raw link codes, not normalized floats or values sampled from an SDR
PNG. Run with Python 3.11 or newer:

```sh
python3 -I -B tests/host/hdr.py "$run"
```

A passing file check cannot rule out an intervening mode change. Inspect
the full trace as well. Each pair must identify the same confirmed frame. Each phase must advance
on every output. Retry the measurement if the frame changes inside a pair.
Use unrotated scale-1 displays, neutral temperature, no ICC profiles, fixed
refresh, Vulkan composition and 203-nit white. The checker compares the RGB levels with
the expected transforms, including the HDR shoulder. It needs two distinct
highlight patches above reference white and below the reported peak. A
6-bit SDR peer must use full-range RGB. HDR still requires at least 10 bits.

## Native probes

By default, `--probe` leaves KMS pending and never opens a primary DRM node.
Opening one could implicitly acquire DRM master. Use `--probe --kms-stdin` with
an already open, dedicated KMS descriptor on standard input. In the isolated
test guest only, use Bash to select the pinned kernel's VKMS device before
opening it. QEMU's display can own the first card.

```bash
(
  cards=(/sys/bus/faux/devices/vkms/drm/card[0-9]*)
  if (( ${#cards[@]} != 1 )) || [[ ! ${cards[0]##*/} =~ ^card[0-9]+$ ]]; then
    echo "Expected exactly one VKMS card" >&2
    exit 1
  fi
  grep -qx connected "${cards[0]}"/card*-*/status </dev/null || exit 1
  yambaru --probe --kms-stdin < "/dev/dri/${cards[0]##*/}"
)
```

## Reproduce a trace

```sh
nix develop -c cargo xtask replay tests/traces/pad.trace
```

The first record sets the seed. Each following record starts with an absolute
microsecond timestamp. `motion` takes raw unaccelerated X and Y counts; `sample`
draws a pair from the seeded generator. `pad` and `recalibrate` use the X-axis
resolution in counts per millimeter. Replay compares state and effects and prints
the resulting motions. For CI failures, download the `verification-failure` artifact and
pass the saved trace path to the same command at the recorded commit. For raw
device failures, use the VM check instead. Its log in `target/ci/verify.log`
includes the client events and session snapshots with revisions and frames.
The artifact also includes the guest device definitions and lockfile hashes.

## Target demo

The goal is precise trackpad control, mixed HDR and SDR, and custom effects in one desktop. The design combines [niri’s scrolling workspaces](https://niri-wm.github.io/niri/Workspaces.html) with [Mango’s layouts](https://mangowm.github.io/docs/wm/window-management/layouts/) and [tags](https://mangowm.github.io/docs/wm/window-management/rules/). Each window has one home, optional tags and a placement in each matching workspace.

| Layer | Stack |
|---|---|
| Session | `yambaru` · Rust, [Smithay](https://github.com/Smithay/smithay), Wayland, libseat, udev |
| Runtime | [Compio](https://docs.rs/compio/latest/compio/runtime/struct.Runtime.html) on one thread · io_uring with polling fallback · optional `compio-calloop` |
| Trackpad | Unaccelerated libinput motion · Yambaru’s analytic MacBook curve in Rust · native three-finger drag with a local Nix override · four-finger navigation |
| Graphics | Vulkan via ash · linear RGBA16F · WGSL via Naga · DMA-BUF · atomic DRM/KMS · HDR10 |
| Desktop | `yam` CLI · Unix socket IPC · TOML · Waybar · XWayland · PipeWire and portals |
| Build | `flake.nix` · default [numtide/devshell](https://github.com/numtide/devshell/blob/main/flake.nix) · NixOS and Home Manager |
| Tests | Rust replay · headless Wayland · NixOS QEMU/KVM · VKMS · uinput · Mesa Lavapipe |

**Qualification scenario, not a claim of hardware support.** Select text and drag a browser tab and a file with three fingers. Use four fingers to switch projects. Share a browser across two monitors through a tag, transfer control, unplug one display and restore both layouts on reconnect. Play HDR video beside an SDR editor. Apply a custom panel effect and capture an SDR image. The editor’s white level stays stable.

## Architecture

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

**Main loop.** One Compio thread owns Smithay, policy, Vulkan recording and submission, and KMS commits. Publish a revision after each validated action batch. Release state borrows before awaiting. Use local tasks for sockets and files. Observe GPU completion asynchronously. Require measured frame timing and queue contention before introducing a render thread.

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

## Test pipeline

### Integration checks

See [Build and check](#build-and-check) for the feature suites. CI checks the Rust workspace, replays seeded input, runs private Wayland clients and boots VKMS guests on Linux KVM. The nightly job expands the replay seeds.

```sh
nix develop -c cargo xtask input
nix build -L .#checks.x86_64-linux.yambaru-headless
nix build -L .#checks.x86_64-linux.yambaru-vm
nix flake check -L
```

| Check | Fixture | Pass condition |
|---|---|---|
| Rust replay | Manual clock, fixed seed and ordered actions. Replay timestamped unaccelerated pad deltas. | Identical state and effects on replay. Check focus, ownership and placements against an independent model. Test both sides of timing boundaries. |
| Headless Wayland | Manual clock, private runtime directory, two [Wayland clients](https://docs.rs/wayland-client/latest/wayland_client/) with XDG and SHM, test-only input channel and virtual outputs at 100% and 150%. | Delay a configure acknowledgement, destroy a surface and unplug an output. Check both relative deltas, pointer lock, focus, geometry and buffer release. Run supported [WLCS](https://github.com/canonical/wlcs) cases. |
| Offscreen Vulkan | Lavapipe, fixed clock, fixed dither seed and synthetic patches. | Compare color against the CPU reference within tolerance. Check privacy and buffer lifetime. |
| NixOS VM | Real seat, kernel input, udev, libinput, Wayland and DRM. | Prove input delivery, selection, cross-client drag and a completed page flip. Match observable outcomes and causal order across runs. |
| Native qualification | Framework touchpad and a separately authorized HDR test system with HDR and SDR displays. The Radeon RX 6900 XT trial is skipped. | Verify touchpad feel, display link depth, HDR signaling and latency on the actual devices. |

### VM fixture and first regression

1. **Boot.** Define `tests/vm/default.nix` with [`pkgs.testers.runNixOSTest`](https://nix.dev/tutorials/nixos/integration-testing-using-virtual-machines.html). Pin the guest through `flake.lock`. Load [VKMS](https://docs.kernel.org/gpu/vkms.html) with `boot.kernelModules = [ "vkms" ];` and set `hardware.uinput.enable = true;`. Run Yambaru as the active unprivileged tty user. Select DRM by driver name and fix the SDR mode, scale and locale.

2. **Create devices.** Give a guest helper access to [uinput](https://docs.kernel.org/input/uinput.html). Create a keyboard, mouse and [Type B touchpad](https://docs.kernel.org/input/multi-touch-protocol.html) with four or more slots, realistic axis ranges, resolutions, `BTN_TOUCH` and finger-count keys. Base the descriptor on a sanitized [libinput recording](https://wayland.freedesktop.org/libinput/doc/latest/tools.html). Assert [udev classification](https://wayland.freedesktop.org/libinput/doc/latest/device-configuration-via-udev.html) as `ID_INPUT_TOUCHPAD=1`. Set [`ID_INTEGRATION=internal`](https://github.com/mix-mirror/libinput/blob/1.32.0/src/evdev-mt-touchpad.c#L2751-L2766) on the guest test pad before libinput opens it.

3. **Synchronize.** Wait for `yam snapshot` to report native drag, Yambaru acceleration, the expected speed and pad resolution. Map clients A and B at fixed positions and wait for a flip. Verify mouse focus and key delivery to A, then reset the seat before the touchpad cases. Pace input inside the guest. Advance assertions on client events, `yam` revisions or presented frame IDs with a timeout.

4. **Drive the pad.** Emit slot, tracking ID and X/Y changes, ending each frame with `SYN_REPORT`. Lift with tracking ID `-1`. Verify fine pointing, text selection and one application of gain per motion event in both pointing and drag traces. With tapping enabled, replay a fast start that stock libinput classifies as a swipe. Require a left press and the first nonzero motion from the same input frame, with zero swipe events. Drag a known file URI from A to B with three fingers, continue with two, then lift. Assert one logical press and release, one matching payload at B, unchanged workspace and an idle seat.

5. **Exercise failure paths.** Check the same fast trace with tapping disabled and on an external pad against stock behavior. Test immediate three-finger recontact, 3→1 release and device removal during drag. Removal must cancel the drag, clear grabs and deliver zero drops. Recreate the pad and verify its profile. Test four-finger navigation and locking during a drag separately.

### Reproduce a failure

On failure, save the seed, minimized trace, commit, lockfile hash, device descriptor, client events, `yam` revisions and frame IDs in CI. Use synthetic images for pixel diffs. `nix develop -c cargo xtask replay <trace>` replays policy events locally. Rerun raw device traces in the VM. Debug interactively with the nested backend and `WAYLAND_DISPLAY="$test_socket" foot`.
