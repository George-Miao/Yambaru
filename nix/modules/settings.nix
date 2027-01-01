{ lib }:
let
  inherit (lib) mkOption types;
  inherit (types)
    addCheck
    attrsOf
    enum
    listOf
    nullOr
    ;
  inherit (types.ints) between;

  table = options: types.submodule { inherit options; };
  optional =
    type: description:
    mkOption {
      inherit description;
      type = nullOr type;
      default = null;
    };
  # Rust str::trim uses Unicode White_Space. Match whole multibyte
  # sequences even when Nix evaluates the expression in a byte locale.
  space = builtins.fromJSON ''"([[:space:]]|\u0085|\u00a0|\u1680|\u2000|\u2001|\u2002|\u2003|\u2004|\u2005|\u2006|\u2007|\u2008|\u2009|\u200a|\u2028|\u2029|\u202f|\u205f|\u3000)"'';
  nonBlank = s: builtins.match "${space}*" s == null;
  exact = s: s != "" && builtins.match "${space}.*|.*${space}" s == null;
  # Submodule substitution rebuilds attrsOf and can discard an addCheck on
  # the outer type. Check selector names on the merged option instead.
  named =
    valid: type: description:
    optional (attrsOf type) description
    // {
      apply =
        attrs:
        assert lib.assertMsg (
          attrs == null || lib.all valid (builtins.attrNames attrs)
        ) "Invalid name in Yambaru settings: ${description}";
        attrs;
    };

  mouse = {
    natural_scroll = optional types.bool "Scroll in the direction of finger movement.";
    left_handed = optional types.bool "Swap the primary and secondary buttons.";
  };
  pad = table (
    mouse
    // {
      drag = optional types.bool "Enable native three-finger drag.";
      tap = optional types.bool "Tap to click.";
      speed = optional (addCheck types.number (n: n >= -1 && n <= 1)) "Acceleration speed from -1 to 1.";
      resolution_x = optional (between 1 4294967295) "Override both axes' resolution in counts per millimeter.";
      disable_while_typing = optional types.bool "Suppress touchpad input while typing.";
    }
  );

  touchscreen = table {
    output = mkOption {
      type = addCheck types.str exact;
      description = "Exact connector name. Ignore touches while this output is unavailable.";
    };
  };

  tablet = table {
    output = optional (addCheck types.str exact) "Map to this exact connector while it is available.";
    target = optional (enum [
      "active-output"
      "focused-window"
    ]) "Map to the active display or focused window when the tool enters proximity.";
  };

  scale = addCheck types.number (
    n: n >= 1 && n <= 3 && (builtins.floor (n * 120 + 0.5)) / 120.0 == n
  );
  output = table {
    mirror_of = optional ruleSelector ''
      Present the public workspace of this exact connector on a display-only
      output. A mirror cannot be a source. Requires scale 1, no direct scanout
      and no fullscreen VRR. Changing this setting requires a new session.
    '';
    mirror_private_apps = optional (listOf (addCheck types.str exact)) ''
      Additional exact application IDs to hide only on this mirror. The global
      private_apps list still applies. Reload to update the redactions.
    '';
    mode =
      optional
        (enum [
          "sdr"
          "auto"
          "hdr"
        ])
        ''
          Output signal policy. Defaults to sdr. Both auto and hdr request
          HDR with SDR fallback. Reload to apply. Changing this setting or
          reference white ends screen sharing.
        '';
    vrr =
      optional
        (enum [
          "off"
          "always"
          "fullscreen"
        ])
        ''
          Adaptive refresh on capable displays. Defaults to off. Fullscreen
          waits for a presented fullscreen window on this output.
        '';
    direct_scanout = optional types.bool ''
      Allow direct scanout of eligible fullscreen windows on this output.
      Defaults to false. Reload to apply. Software rendering keeps composing.
    '';
    allow_tearing = optional types.bool ''
      Allow asynchronous flips for eligible fullscreen clients requesting them.
      Requires direct_scanout and VRR off. Defaults to false. Reload to apply.
    '';
    white_nits = optional (between 1 9090) "SDR reference white in nits. Reload to apply.";
    temperature_kelvin = optional (between 2000 10000) ''
      Display temperature in kelvins. Defaults to 6500. Reload to apply;
      screenshots and shared video keep their original colors.
    '';
    icc_profile = optional (addCheck types.str (s: lib.hasPrefix "/" s && validUtf8 4096 s)) ''
      Literal absolute path to an SDR display ICC profile, up to 4096 UTF-8 bytes.
      Reload to apply. HDR, screenshots and shared video are not calibrated.
    '';
    scale = optional scale "Logical scale from 1 to 3 in steps of 1/120.";
    rotation =
      optional
        (addCheck types.int (
          n:
          builtins.elem n [
            0
            90
            180
            270
          ]
        ))
        "Counterclockwise desktop rotation in degrees: 0, 90, 180 or 270. Does not swap the configured timing.";
    timing = optional (table {
      width = mkOption {
        type = between 1 65535;
        description = "Display mode width in physical pixels.";
      };
      height = mkOption {
        type = between 1 65535;
        description = "Display mode height in physical pixels.";
      };
      refresh_mhz = mkOption {
        type = between 1 2147483647;
        description = "Exact refresh rate in millihertz.";
      };
    }) "Try this advertised timing at login and on reconnection. Otherwise use the default.";
  };

  validUtf8 =
    let
      # substring can split a scalar. Match whole UTF-8 sequences, excluding
      # overlong encodings, surrogates and values above U+10FFFF. Build the
      # byte ranges from escapes so this source is itself valid UTF-8.
      octet = i: u: builtins.substring i 1 (builtins.fromJSON ''"\u${u}"'');
      lead = octet 0;
      tail = hex: octet 1 "00${hex}";
      cont = "[${tail "80"}-${tail "bf"}]";
      utf8 = builtins.match (
        "("
        + lib.concatStringsSep "|" [
          (builtins.fromJSON ''"[\u0001-\u007f]"'')
          "[${lead "0080"}-${lead "07ff"}]${cont}"
          "${lead "0800"}[${tail "a0"}-${tail "bf"}]${cont}"
          "[${lead "1000"}-${lead "cfff"}${lead "e000"}-${lead "ffff"}]${cont}${cont}"
          "${lead "d000"}[${tail "80"}-${tail "9f"}]${cont}"
          "${lead "d800\\udc00"}[${tail "90"}-${tail "bf"}]${cont}${cont}"
          "[${lead "d8c0\\udc00"}-${lead "dac0\\udc00"}]${cont}${cont}${cont}"
          "${lead "dbc0\\udc00"}[${tail "80"}-${tail "8f"}]${cont}${cont}"
        ]
        + ")+"
      );
    in
    limit: s: s != "" && builtins.stringLength s <= limit && utf8 s != null;
  # Nix matches bytes. Spell out multibyte controls and boundary whitespace
  # as whole UTF-8 sequences to match Rust's char::is_control and str::trim.
  validText =
    let
      c1 = lib.concatMapStringsSep "|" (n: builtins.fromJSON ''"\u00${lib.toHexString n}"'') (
        lib.range 128 159
      );
      invalid = builtins.match ".*([[:cntrl:]]|${c1}).*|${space}.*|.*${space}";
    in
    limit: s: validUtf8 limit s && invalid s == null;
  ruleSelector = addCheck types.str (validText 255);
  appId = mkOption {
    type = ruleSelector;
    description = "Exact case-sensitive app ID reported by the client, not a trusted identity.";
  };
  rule = table {
    app_id = appId;
    output = optional ruleSelector "Preferred connector name. If disconnected, use ordinary placement.";
    workspace = optional (enum [
      "new"
    ]) "Use the trailing workspace, reusing an empty active workspace.";
    floating = optional types.bool "Open the window floating instead of tiled.";
  };

  corner = enum [
    "top-left"
    "top-right"
    "bottom-left"
    "bottom-right"
  ];
  argv = addCheck (types.nonEmptyListOf types.str) (args: nonBlank (builtins.head args));
  desktop = table {
    drm_lease = optional types.bool ''
      Allow Wayland clients to lease eligible non-desktop connectors, such
      as VR headsets. Desktop outputs are never offered. Disabled by default.
      Set false to override an included profile. Changes require a new login.
    '';
    render_node =
      optional
        (addCheck types.str (
          path:
          let
            match = builtins.match "/dev/dri/renderD([1-9][0-9]{2})" path;
            minor = lib.toInt (builtins.head match);
          in
          match != null && minor >= 128 && minor <= 191
        ))
        ''
          Preferred Vulkan render node at login, for example /dev/dri/renderD129.
          Use a decimal minor from 128 to 191 without leading zeros.
          If unavailable, try the display card and then software rendering.
          Changes require a new session.
        '';
    overview_corners = named ruleSelector.check (types.nonEmptyListOf corner) ''
      Open the overview after dwelling for 300 ms in a configured corner.
      Set one to four distinct corners per exact connector name, up to 64
      connectors. Disabled by default. Included tables merge by connector.
    '';
    workspace_groups = named ruleSelector.check ruleSelector ''
      Switch workspaces together on connected outputs with the same exact group
      label. Set up to 64 connectors, merged by name. Connector names and labels
      must be 1 to 255 UTF-8 bytes without controls or surrounding whitespace.
      Outputs with no group or no connected peers switch independently.
    '';
    rules = optional (listOf rule) ''
      Initial placement for newly mapped independent windows, keyed by exact app ID.
      Each of up to 64 rules must select an output, request a new workspace or enable
      floating. An empty list clears rules from included profiles.
    '';
    autostart = optional (listOf argv) "Up to 32 ordinary commands to launch once at login, without shell expansion.";
    shell = optional (listOf argv) ''
      Up to eight trusted argument vectors to launch once at login with private
      layer-shell access. Use absolute executables for panels and notification
      daemons. Use autostart for ordinary applications. An empty list clears
      commands from included profiles.
    '';
    clipboard_manager =
      optional
        (addCheck (listOf types.str) (
          args:
          args == [ ] || (builtins.isString (builtins.head args) && lib.hasPrefix "/" (builtins.head args))
        ))
        ''
          One trusted ext-data-control-v1 command with an absolute executable.
          It can read and replace the clipboard and primary selection in the background.
          Omit or use an empty list to disable. Changes require a new login.
        '';
    idle_lock_seconds = optional (between 1 86400) "Idle time in seconds before locking. Omit to disable automatic locking.";
    lock_display_off_seconds = optional (between 1 86400) "Idle time under confirmed lock before putting the displays in standby. Omit to leave them on.";
    ipc_reload = optional types.bool ''
      Allow any same-user client with access to the IPC socket, including
      sandboxed status readers, to request a reload of the startup profile.
      Disabled by default. Set false to override an included profile.
      Changes require a new login. SIGHUP works independently.
    '';
    ipc_pick = optional types.bool ''
      Allow any same-user client with access to the IPC socket to open the
      window picker. The client receives window and placement IDs only after
      you select a window and confirm with Enter. Disabled by default.
      Set false to override an included profile. Changes require a new login.
    '';
    ipc_pick_color = optional types.bool ''
      Allow any same-user client with access to the IPC socket to open the
      color picker. The client receives one sRGB color only after you click
      a public window and confirm the preview with Enter. Independent of
      ipc_pick and disabled by default. Set false to override an included
      profile. Changes require a new login.
    '';
    show_fps = optional types.bool ''
      Show each output's measured presentation rate in the lower left corner.
      Disabled by default. Reload to show or hide the counter.
    '';
    screen_reader = optional types.bool ''
      Announce workspace, focus, switcher and dialog changes to screen readers
      through AT-SPI. Requires system AT-SPI services and a running screen reader.
      Disabled by default. Set false to override an included profile.
      Changes require a new login.
    '';
    global_shortcuts = optional types.bool ''
      Allow focused Wayland applications to bind only their configured global
      shortcuts. Requires a portal-enabled installation and a stop-global-shortcuts
      key in every layout. Disabled by default. Changes require a new login.
    '';
    screencast = optional types.bool ''
      Allow requests to share one monitor or window after confirmation.
      Disabled by default. Changes require a new login. Use a portal-enabled system
      installation and keep a stop-sharing shortcut in each keyboard layout.
    '';
    xwayland = optional types.bool ''
      Enable on-demand X11 application support for this session. Disabled by
      default. Changes require a new login. X11 applications share an X server
      and are not isolated from each other.
    '';
  };
  windowSwitches = [
    "switch-window"
    "switch-window-output"
    "switch-window-workspace"
    "switch-window-app"
  ];
  numberedActions = [
    "focus-workspace"
    "move-to-workspace"
    "move-column-to-workspace"
  ];
  modeName = types.strMatching "[a-zA-Z0-9_-]{1,32}";
  binding = table {
    code = optional (between 1 767) "Physical evdev key code, instead of symbol.";
    symbol = optional (addCheck types.str exact) "Level-zero XKB keysym, instead of code.";
    modifiers = optional (listOf (enum [
      "ctrl"
      "alt"
      "shift"
      "super"
    ])) "Required modifiers.";
    trigger = optional (enum [
      "press"
      "release"
      "repeat"
    ]) "Key event that fires this binding.";
    cooldown_ms = optional (between 0 60000) "Minimum interval between activations in milliseconds.";
    action = mkOption {
      type = enum (
        windowSwitches
        ++ numberedActions
        ++ [
          "overview"
          "shortcut-help"
          "enter-mode"
          "focus-left"
          "focus-right"
          "focus-up"
          "focus-down"
          "focus-up-or-previous-workspace"
          "focus-down-or-next-workspace"
          "switch-focus-layer"
          "move-column-left"
          "move-column-right"
          "move-column-to-first"
          "move-column-to-last"
          "focus-column-first"
          "focus-column-last"
          "move-window-up-or-to-previous-workspace"
          "move-window-down-or-to-next-workspace"
          "center-column"
          "center-visible-columns"
          "decrease-column-width"
          "increase-column-width"
          "decrease-window-height"
          "increase-window-height"
          "consume-or-expel-left"
          "consume-or-expel-right"
          "move-column-to-previous-workspace"
          "move-column-to-next-workspace"
          "move-workspace-up"
          "move-workspace-down"
          "next-layout"
          "toggle-layout"
          "toggle-vertical"
          "toggle-grid"
          "toggle-monocle"
          "toggle-deck"
          "toggle-split"
          "rotate-split"
          "cycle-split"
          "increase-master-count"
          "decrease-master-count"
          "cycle-master-width"
          "stack-left"
          "unstack"
          "toggle-tabs"
          "cycle-width"
          "toggle-fit"
          "cycle-height"
          "reset-height"
          "toggle-presentation"
          "zoom-in"
          "zoom-out"
          "reset-zoom"
          "toggle-floating"
          "toggle-always-on-top"
          "toggle-sticky"
          "toggle-window-tag"
          "toggle-workspace-subscription"
          "toggle-maximized"
          "toggle-fullscreen"
          "toggle-simulated-fullscreen"
          "minimize"
          "restore-minimized"
          "stash"
          "scratchpad"
          "toggle-scratchpad"
          "cycle-scratchpad"
          "toggle-scratch-workspace"
          "previous-workspace"
          "next-workspace"
          "move-to-previous-workspace"
          "move-to-next-workspace"
          "lock"
          "assist-window"
          "global-shortcut"
          "stop-global-shortcuts"
          "stop-sharing"
          "switch-sharing"
          "screenshot"
          "screenshot-output"
          "screenshot-window"
          "close"
          "quit"
          "spawn"
          "replace-terminal"
        ]
      );
      description = "Desktop action to perform.";
    };
    workspace = optional (between 1 65535) "One-based position on the keyboard output, required only by numbered workspace actions.";
    label = optional types.str ''
      Searchable shortcut help label instead of the action description.
      Use 1 to 96 UTF-8 bytes, with no control characters or surrounding whitespace.
    '';
    app_id = optional (types.strMatching "[a-zA-Z0-9._-]{1,255}") ''
      Exact case-sensitive Wayland application ID for global-shortcut, assist-window
      or the focused source of replace-terminal.
    '';
    name = optional (types.strMatching "[a-zA-Z0-9._-]{1,64}") ''
      Case-sensitive scratchpad, shortcut mode, global shortcut ID or workspace tag.
      Tags use 1 to 64 ASCII letters, digits, dots, underscores or dashes.
      Bindings for the same scratchpad must use identical commands.
    '';
    command = optional argv ''
      Literal argument vector for spawn, scratchpad, replace-terminal or assist-window.
      For assist-window, use a trusted helper with an absolute executable path.
      Press its base Super shortcut while the matching window is focused.
    '';
  };
  xkbName = types.strMatching "[a-zA-Z0-9_-]+";
  keyboard = table {
    rules = optional xkbName "XKB rules name.";
    model = optional xkbName "XKB keyboard model.";
    layouts = optional (listOf xkbName) "Up to four XKB layouts.";
    variants = optional (listOf (types.strMatching "[a-zA-Z0-9_-]*")) "One variant per layout, with empty strings for defaults.";
    options = optional (listOf (types.strMatching "[a-zA-Z0-9_-]+(:[a-zA-Z0-9_-]+)+")) "XKB options.";
    memory = optional (enum [
      "global"
      "per-window"
    ]) "How to remember the active keyboard layout.";
    repeat_delay_ms = optional (between 1 5000) "Delay before key repeat in milliseconds.";
    repeat_rate_hz = optional (between 0 100) "Key repeats per second, or zero to disable.";
    caps_lock = optional types.bool "Initial Caps Lock state.";
    num_lock = optional types.bool "Initial Num Lock state.";
    bindings = optional (listOf binding) "Replace the default desktop shortcuts. An empty list leaves only extra_bindings.";
    extra_bindings = optional (listOf binding) ''
      Add shortcuts to the defaults or explicit bindings after resolving includes.
      An empty list clears inherited additions. Conflicting shortcuts are rejected.
    '';
    modes = named modeName.check (types.nonEmptyListOf binding) ''
      Up to 32 one-command modes, each with 1 to 64 press bindings without
      cooldowns. Names use 1 to 32 ASCII letters, digits, underscores or dashes.
      Use enter-mode with a matching name to open or chain modes. Escape cancels.
      Included tables merge by name; each list replaces the earlier list.
    '';
  };

  duration = optional (between 0 2000) "Transition duration in milliseconds; zero skips the transition.";
  motion = table {
    reduced = optional types.bool "Skip all window transitions.";
    open_ms = duration;
    move_ms = duration;
    resize_ms = duration;
    close_ms = duration;
    settle_ms = duration;
  };
  byte = between 0 255;
  style = {
    radius = optional byte "Corner radius in logical pixels.";
    ring = optional byte "Focus ring width in logical pixels.";
    shadow = optional byte "Shadow reach in logical pixels.";
    opacity = optional (between 1 255) "Window opacity in 255ths.";
    inactive_dim = optional byte "Inactive window dimming in 255ths.";
    preview_dim = optional byte "Preview dimming in 255ths.";
    backdrop_dim = optional byte "Backdrop dimming in 255ths.";
    shadow_alpha = optional byte "Shadow opacity in 255ths.";
  };
  appearanceRule = table (style // { app_id = appId; });
  window = table (
    style
    // {
      rules = optional (listOf appearanceRule) ''
        Override at least one window style field per exact app ID, up to 64 rules.
        Omitted fields inherit the global window style. An empty list clears
        appearance rules from included profiles.
      '';
      motion = optional motion "Window motion settings.";
      background_fps = named exact (between 1 30) "Hidden-window frame limits by exact app ID.";
    }
  );
  scene = table {
    private_apps = optional (listOf (addCheck types.str exact)) "Exact protected application IDs.";
    window = optional window "Window appearance, motion and hidden-window frame limits.";
  };

  # TOML has no null. Preserve explicit empty tables and lists, including bindings = [].
  omitNulls =
    value:
    if builtins.isAttrs value then
      lib.mapAttrs (_: omitNulls) (lib.filterAttrs (_: v: v != null) value)
    else if builtins.isList value then
      map omitNulls value
    else
      value;
  checkBinding =
    inMode: b:
    let
      requiresSuper = b.action == "global-shortcut" || b.action == "assist-window";
    in
    assert lib.assertMsg (
      (b ? code) != (b ? symbol)
    ) "Yambaru bindings require exactly one of code or symbol.";
    assert lib.assertMsg (lib.elem b.action numberedActions == (b ? workspace))
      "Yambaru numbered workspace shortcuts require a workspace position; other actions do not accept one.";
    assert lib.assertMsg (
      lib.elem b.action [
        "scratchpad"
        "enter-mode"
        "global-shortcut"
        "toggle-window-tag"
        "toggle-workspace-subscription"
      ] == (b ? name)
    ) "Set name exactly for scratchpads, shortcut modes, global shortcuts and workspace tags.";
    assert lib.assertMsg (
      (requiresSuper || b.action == "replace-terminal") == (b ? app_id)
    ) "Set app_id exactly for global-shortcut, assist-window and replace-terminal.";
    assert lib.assertMsg (
      !requiresSuper || lib.elem "super" (b.modifiers or [ ])
    ) "Yambaru global-shortcut and assist-window require Super.";
    assert lib.assertMsg (
      !inMode || (!requiresSuper && b.action != "stop-global-shortcuts")
    ) "Yambaru global shortcuts, their stop key and assist-window cannot be bound in a mode.";
    assert lib.assertMsg (
      b.action != "enter-mode" || modeName.check b.name
    ) "Yambaru mode names require 1 to 32 ASCII letters, digits, underscores or dashes.";
    assert lib.assertMsg (
      lib.elem b.action [
        "spawn"
        "scratchpad"
        "replace-terminal"
        "assist-window"
      ] == (b ? command)
    ) "Set command exactly for spawn, scratchpad, replace-terminal and assist-window.";
    assert lib.assertMsg (
      b.action != "assist-window" || lib.hasPrefix "/" (builtins.head b.command)
    ) "Yambaru assist-window requires an absolute executable path.";
    assert lib.assertMsg (
      !(b ? label) || validText 96 b.label
    ) "Yambaru shortcut labels require 1 to 96 UTF-8 bytes without controls or surrounding whitespace.";
    assert lib.assertMsg (lib.allUnique (b.modifiers or [ ])) "Duplicate Yambaru shortcut modifier.";
    assert lib.assertMsg (
      !(lib.elem b.action windowSwitches)
      || (lib.elem "alt" (b.modifiers or [ ]) && b.trigger or "press" == "press")
    ) "Yambaru ${b.action} bindings require a key press with Alt.";
    assert lib.assertMsg (
      !inMode || !(lib.elem b.action windowSwitches)
    ) "Yambaru window switching is unavailable inside a keyboard mode.";
    assert lib.assertMsg (
      !(
        inMode
        || requiresSuper
        || lib.elem b.action [
          "lock"
          "stop-sharing"
          "switch-sharing"
          "stop-global-shortcuts"
          "enter-mode"
        ]
      )
      || (b.trigger or "press" == "press" && b.cooldown_ms or 0 == 0)
    ) "Yambaru ${b.action} bindings require a key press and no cooldown.";
    assert lib.assertMsg (
      b.trigger or "press" == "press"
      || !(lib.elem b.action [
        "shortcut-help"
        "toggle-vertical"
        "toggle-grid"
        "toggle-monocle"
        "toggle-deck"
        "toggle-split"
        "rotate-split"
        "cycle-split"
        "increase-master-count"
        "decrease-master-count"
        "cycle-master-width"
        "stack-left"
        "unstack"
        "toggle-tabs"
        "cycle-width"
        "toggle-fit"
        "cycle-height"
        "reset-height"
        "toggle-presentation"
        "zoom-in"
        "zoom-out"
        "reset-zoom"
        "toggle-floating"
        "toggle-always-on-top"
        "toggle-sticky"
        "toggle-window-tag"
        "toggle-workspace-subscription"
        "toggle-maximized"
        "toggle-fullscreen"
        "toggle-simulated-fullscreen"
        "minimize"
        "restore-minimized"
        "stash"
        "scratchpad"
        "toggle-scratchpad"
        "cycle-scratchpad"
        "screenshot"
        "screenshot-output"
        "screenshot-window"
        "toggle-scratch-workspace"
        "replace-terminal"
        "move-to-previous-workspace"
        "move-to-next-workspace"
        "move-column-left"
        "move-column-right"
        "move-column-to-first"
        "move-column-to-last"
        "move-window-up-or-to-previous-workspace"
        "move-window-down-or-to-next-workspace"
        "center-column"
        "center-visible-columns"
        "decrease-column-width"
        "increase-column-width"
        "decrease-window-height"
        "increase-window-height"
        "consume-or-expel-left"
        "consume-or-expel-right"
        "move-to-workspace"
        "move-column-to-workspace"
        "move-column-to-previous-workspace"
        "move-column-to-next-workspace"
        "move-workspace-up"
        "move-workspace-down"
      ])
    ) "Yambaru ${b.action} bindings require a key press.";
    assert lib.assertMsg (
      b.trigger or "press" != "repeat"
      || !(lib.elem b.action [
        "spawn"
        "close"
        "quit"
      ])
    ) "Yambaru cannot repeat spawn, close or quit.";
    true;
  checkRules =
    name: rules:
    assert lib.assertMsg (builtins.length rules <= 64) "Yambaru supports up to 64 ${name} rules.";
    assert lib.assertMsg (lib.allUnique (map (r: r.app_id) rules)) "Duplicate Yambaru ${name} app ID.";
    true;
  check =
    settings:
    let
      keys = settings.keyboard or { };
      shortcuts = (keys.bindings or [ ]) ++ (keys.extra_bindings or [ ]);
      modes = builtins.attrValues (keys.modes or { });
      hasAction = action: lib.any (binding: binding.action == action) shortcuts;
      grants = lib.filter (b: b.action == "global-shortcut") shortcuts;
      stopGlobal = hasAction "stop-global-shortcuts";
      inheritsBindings = settings ? include && (!(keys ? bindings) || !(keys ? extra_bindings));
      zoomIn = b: b.action == "zoom-in";
      stash = hasAction "stash";
      scratchpads = lib.groupBy (b: b.name) (lib.filter (b: b.action == "scratchpad") shortcuts);
      toggleScratchpad = hasAction "toggle-scratchpad";
      # Defaults supply the recovery shortcuts. Either list can inherit one
      # from an include. The compositor checks reachability after merging.
      replaced = keys ? bindings && (!(settings ? include) || keys ? extra_bindings);
      layouts = keys.layouts or [ ];
      variants = keys.variants or [ ];
      inheritedLayouts = settings ? include && !(keys ? layouts);
      outputs = settings.outputs or { };
      checkOutput =
        name:
        let
          head = outputs.${name};
        in
        # The combined TOML can inherit direct_scanout from an include.
        assert lib.assertMsg (
          !(head.allow_tearing or false)
          || (
            (head.direct_scanout or (settings ? include)) && (head.vrr or "off") == "off" && !(head ? mirror_of)
          )
        ) "Yambaru allow_tearing requires direct_scanout and VRR off.";
        if !(head ? mirror_of || head ? mirror_private_apps) then
          true
        else
          assert lib.assertMsg (ruleSelector.check name) "Invalid Yambaru mirror connector name.";
          # An included profile can supply the source. The compositor checks
          # the complete topology after merging all output settings.
          assert lib.assertMsg (
            head ? mirror_of || settings ? include
          ) "Yambaru mirror_private_apps requires mirror_of.";
          assert lib.assertMsg (
            !(head ? mirror_of) || !((outputs.${head.mirror_of} or { }) ? mirror_of)
          ) "A Yambaru mirror cannot mirror itself or another mirror.";
          assert lib.assertMsg (
            (head.scale or 1) == 1 && !(head.direct_scanout or false) && (head.vrr or "off") != "fullscreen"
          ) "Yambaru mirrors require scale 1, no direct_scanout and no fullscreen VRR.";
          true;
      corners = settings.desktop.overview_corners or { };
      groups = settings.desktop.workspace_groups or { };
      rules = settings.desktop.rules or [ ];
      appearance = settings.scene.window.rules or [ ];
    in
    # Validate the combined settings, not individual module contributions.
    assert lib.all checkOutput (builtins.attrNames outputs);
    assert lib.assertMsg (lib.all (mapping: (mapping ? output) != (mapping ? target)) (
      builtins.attrValues (settings.tablets or { })
    )) "Each Yambaru tablet requires exactly one output or target.";
    assert lib.assertMsg (
      builtins.length (builtins.attrNames groups) <= 64
    ) "Yambaru supports workspace groups on up to 64 connectors.";
    assert lib.assertMsg (
      builtins.length (builtins.attrNames corners) <= 64
    ) "Yambaru supports overview corners on up to 64 connectors.";
    assert lib.assertMsg (lib.all lib.allUnique (
      builtins.attrValues corners
    )) "Duplicate Yambaru overview corner on the same connector.";
    assert checkRules "placement" rules;
    assert lib.assertMsg (lib.all (r: r ? output || r ? workspace || r.floating or false)
      rules
    ) "Each Yambaru placement rule must select an output, request a new workspace or enable floating.";
    assert checkRules "appearance" appearance;
    assert lib.assertMsg (lib.all (
      r: removeAttrs r [ "app_id" ] != { }
    ) appearance) "Each Yambaru appearance rule must set at least one style field.";
    assert lib.assertMsg (
      builtins.length (settings.desktop.autostart or [ ]) <= 32
    ) "Yambaru supports up to 32 autostart commands.";
    assert lib.assertMsg (
      builtins.length (settings.desktop.shell or [ ]) <= 8
    ) "Yambaru supports up to eight trusted shell commands.";
    assert lib.assertMsg (builtins.length layouts <= 4) "Yambaru supports up to four keyboard layouts.";
    assert lib.assertMsg (lib.allUnique (keys.options or [ ])) "Duplicate Yambaru XKB option.";
    assert lib.assertMsg (
      if inheritedLayouts then
        builtins.length variants <= 4
      else
        variants == [ ] || builtins.length variants == builtins.length layouts
    ) "Yambaru keyboard variants must align with layouts.";
    assert lib.all (checkBinding false) shortcuts;
    assert lib.assertMsg (
      !(stopGlobal || grants != [ ]) || (settings.desktop.global_shortcuts or (settings ? include))
    ) "Yambaru global shortcut bindings require desktop.global_shortcuts.";
    assert lib.assertMsg (
      !(settings.desktop.global_shortcuts or false) || stopGlobal || inheritsBindings
    ) "Yambaru global shortcuts require a stop-global-shortcuts key.";
    assert lib.assertMsg (lib.allUnique (
      map (b: "${b.app_id}:${b.name}") grants
    )) "Duplicate Yambaru global shortcut for the same application and action.";
    assert lib.assertMsg (builtins.length modes <= 32) "Yambaru supports up to 32 keyboard modes.";
    assert lib.assertMsg (lib.all (
      rows: builtins.length rows <= 64
    ) modes) "Yambaru supports up to 64 bindings per keyboard mode.";
    assert lib.all (lib.all (checkBinding true)) modes;
    # No default shortcut exits zoom. An include can supply one in either
    # base list; the compositor checks reachability in each merged layout.
    assert lib.assertMsg
      (
        inheritsBindings
        || !(lib.any zoomIn shortcuts || lib.any (lib.any zoomIn) modes)
        || hasAction "zoom-out"
        || hasAction "reset-zoom"
      )
      "Yambaru zoom-in requires zoom-out or reset-zoom in keyboard.bindings or keyboard.extra_bindings.";
    assert lib.assertMsg (lib.all
      (aliases: lib.all (b: b.command == (builtins.head aliases).command) aliases)
      (builtins.attrValues scratchpads)
    ) "Yambaru scratchpad bindings with the same name must use identical commands.";
    assert lib.assertMsg (
      !replaced || !(settings.desktop.screencast or false) || hasAction "stop-sharing"
    ) "Yambaru screen sharing requires a stop-sharing shortcut when replacing the default bindings.";
    assert lib.assertMsg (
      !replaced || !(hasAction "minimize") || hasAction "restore-minimized"
    ) "Yambaru minimize requires a restore-minimized shortcut when replacing the default bindings.";
    assert lib.assertMsg
      (
        !replaced
        || (stash && toggleScratchpad)
        || !(stash || toggleScratchpad || hasAction "cycle-scratchpad" || scratchpads != { })
      )
      "Yambaru scratchpads require stash and toggle-scratchpad shortcuts when replacing the default bindings.";
    settings;
in
mkOption {
  description = "Version 1 desktop settings for yambaru/config.toml, or null to leave the file unmanaged.";
  default = null;
  apply =
    settings:
    if settings == null then
      null
    else
      check (
        omitNulls (if settings.include == [ ] then removeAttrs settings [ "include" ] else settings)
      );
  type = nullOr (table {
    version = mkOption {
      type = between 1 1;
      default = 1;
      description = "Configuration format version.";
    };
    include = mkOption {
      type = listOf (addCheck types.str nonBlank);
      default = [ ];
      description = ''
        Version 1 profiles to merge in order before these settings.
        Relative paths resolve from the including file. Arrays replace earlier arrays.
      '';
    };
    touchpad = optional pad "Default touchpad settings.";
    pads = named nonBlank pad "Touchpad overrides by device path or name.";
    mouse = optional (table mouse) "Default mouse settings.";
    mice = named nonBlank (table mouse) "Mouse overrides by device path or name.";
    touchscreens = named nonBlank touchscreen ''
      Touchscreen mappings by ID_PATH or device name. ID_PATH takes precedence.
    '';
    tablets = named nonBlank tablet ''
      Drawing tablet mappings by exact ID_PATH or device name. ID_PATH takes precedence.
    '';
    outputs = named exact output "Output settings by exact connector name.";
    keyboard = optional keyboard "Keyboard and shortcut settings.";
    desktop = optional desktop "Desktop startup, idle lock, overview, workspace groups and initial window placement settings.";
    scene = optional scene "Desktop scene settings.";
  });
}
