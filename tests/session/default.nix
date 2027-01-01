{
  pkgs,
  yambaru,
  session,
  nixosModule,
  homeModule,
  libinput,
  clients,
}:
let
  inherit (pkgs) lib;
  system =
    modules:
    (import (pkgs.path + "/nixos/lib/eval-config.nix") {
      inherit pkgs;
      system = pkgs.stdenv.hostPlatform.system;
      modules = [
        {
          system.stateVersion = "26.05";
          services.displayManager = {
            enable = true;
            sessionPackages = [ pkgs.niri ];
            defaultSession = "niri";
          };
        }
      ]
      ++ modules;
    }).config;
  baseline = system [ ];
  off = system [ nixosModule ];
  on = system [
    nixosModule
    { programs.yambaru.enable = true; }
  ];
  hasLockerPam = config: config.security.pam.services ? swaylock;
  sessions = config: config.services.displayManager.sessionPackages;

  portal = import ../../nix/portal.nix { inherit pkgs; };
  castPackage = yambaru.withPortal portal;
  castSession = import ../../nix/session.nix {
    inherit pkgs;
    yambaru = castPackage;
  };
  castServices = {
    programs.yambaru.portals.enable = true;
    xdg.portal.enable = true;
    services.dbus.enable = true;
    services.pipewire = {
      enable = true;
      wireplumber.enable = true;
    };
  };
  withoutDesktop = system [
    nixosModule
    castServices
  ];
  sharing = system [
    nixosModule
    castServices
    {
      programs.yambaru.enable = true;
      xdg.portal.config.common.default = [ "gtk" ];
      xdg.portal.config.niri.default = [ "gnome" ];
    }
  ];

  # Evaluate the exported module's own options and collect its output definitions.
  # No Home Manager input, activation or emulation of its option defaults.
  home =
    options:
    (lib.evalModules {
      specialArgs = { inherit pkgs; };
      modules = [
        homeModule
        {
          options.home.packages = lib.mkOption {
            type = lib.types.listOf lib.types.package;
            default = [ ];
          };
          options.xdg.configFile = lib.mkOption {
            type = lib.types.attrsOf lib.types.raw;
            default = { };
          };
          config.wayland.windowManager.yambaru = options;
        }
      ];
    }).config;
  disabled = home { };
  bare = home { enable = true; };
  systemInstall = home {
    enable = true;
    package = null;
    settings.desktop.overview_corners = corners;
    settings.desktop.workspace_groups = groups;
  };
  configured =
    settings:
    home {
      enable = true;
      inherit settings;
    };
  file = settings: (configured settings).xdg.configFile."yambaru/config.toml".source;
  rejected =
    settings:
    !(builtins.tryEval (
      builtins.deepSeq (configured settings).wayland.windowManager.yambaru.settings true
    )).success;
  base = file {
    desktop.drm_lease = true;
    desktop.ipc_reload = true;
    desktop.render_node = "/dev/dri/renderD191";
    scene.window.rules = [
      {
        app_id = "from-settings";
        radius = 200;
      }
    ];
    keyboard = {
      repeat_rate_hz = 31;
      bindings = [
        {
          code = 33;
          modifiers = [ "super" ];
          action = "quit";
        }
        {
          code = 21;
          modifiers = [ "super" ];
          action = "replace-terminal";
          app_id = "from-settings";
          command = [
            "sh"
            "-ec"
            ''
              test "$WAYLAND_SOCKET" -ge 3
              test -S "/proc/self/fd/$WAYLAND_SOCKET"
              export WAYLAND_DEBUG=client
              exec foot --app-id=settings-viewer 2>"$XDG_RUNTIME_DIR/settings-viewer.trace"
            ''
          ];
        }
        {
          code = 16;
          modifiers = [ "super" ];
          action = "close";
        }
      ];
    };
  };
  disableReload = file {
    include = [ "base.toml" ];
    desktop.ipc_reload = false;
    desktop.ipc_pick = false;
    desktop.ipc_pick_color = false;
  };
  profile = file {
    include = [ "base.toml" ];
    outputs = {
      Virtual-1 = {
        mode = "sdr";
        scale = 1.5;
        # Do not round this to VKMS's 60 Hz mode.
        timing = {
          width = 1280;
          height = 720;
          refresh_mhz = 60001;
        };
      };
      DP-1.mode = "auto";
      DP-2 = {
        mode = "hdr";
        white_nits = 180;
        temperature_kelvin = 4100;
        vrr = "fullscreen";
        direct_scanout = true;
        scale = 121.0 / 120;
        rotation = 270;
      };
    };
    keyboard.repeat_delay_ms = 325;
    scene.window.radius = 8;
    desktop.autostart = [
      [
        "sh"
        "-ec"
        ''
          test "$XDG_CURRENT_DESKTOP" = Yambaru
          test "$XDG_SESSION_DESKTOP" = yambaru
          test "$DESKTOP_SESSION" = yambaru
          test "$XDG_SESSION_TYPE" = wayland
          test "$WAYLAND_DISPLAY" = yambaru-0
          test -z "''${DISPLAY+x}''${WAYLAND_SOCKET+x}"
          export WAYLAND_DEBUG=client
          exec foot --app-id=from-settings 2>"$XDG_RUNTIME_DIR/from-settings.trace"
        ''
      ]
    ];
  };
  mirrorProfile = file {
    outputs.Projector = {
      mirror_of = "Panel";
      mirror_private_apps = [ "org.example.Chat" ];
      vrr = "always";
      rotation = 90;
      scale = 1;
      direct_scanout = false;
    };
  };
  lockBinding = overrides: {
    keyboard.bindings = [
      (
        {
          code = 38;
          modifiers = [ "super" ];
          action = "lock";
        }
        // overrides
      )
    ];
  };
  lockProfile = file (
    lockBinding {
      trigger = "press";
      cooldown_ms = 0;
    }
    // {
      desktop.idle_lock_seconds = 86400;
      desktop.lock_display_off_seconds = 30;
    }
  );

  shellProfile = file {
    desktop = {
      # Shell commands have a separate, smaller limit from ordinary clients.
      shell = lib.genList (index: [
        "waybar"
        "-c"
        "panel ${toString index}"
        ""
      ]) 8;
      autostart = lib.replicate 32 [ "foot" ];
      clipboard_manager = [
        "/opt/bin/manager"
        "a label"
        ""
      ];
    };
  };
  clearShell = file {
    include = [ "panels.toml" ];
    desktop.shell = [ ];
    desktop.clipboard_manager = [ ];
  };

  corners = {
    eDP-1 = [
      "top-left"
      "bottom-right"
    ];
    "Virtual.2" = [
      "top-left"
      "top-right"
      "bottom-left"
      "bottom-right"
    ];
  };
  cornerMap = count: {
    desktop.overview_corners = lib.genAttrs (lib.genList (i: "DP-${toString i}") count) (_: [
      "top-left"
    ]);
  };
  groups = {
    outPath = "Desk A";
    "DP-\"test" = "desk\\left";
    eDP-1 = "Desk A";
    "Virtual.2" = "Desk A";
    DP-1 = "desk A";
  };
  groupMap = count: {
    desktop.workspace_groups = lib.mkMerge [
      (lib.genAttrs (lib.genList (i: "DP-${toString i}") count) (_: "Desk"))
      { eDP-1 = "Desk"; }
    ];
  };
  longestSelector = (lib.concatStrings (lib.replicate 127 "é")) + "x";
  placementList = count: {
    desktop.rules = lib.genList (index: {
      app_id = "org.example.App${toString index}";
      floating = true;
    }) count;
  };
  appearanceList = count: {
    scene.window.rules = lib.genList (index: {
      app_id = "org.example.App${toString index}";
      ring = 0;
    }) count;
  };
  placement = file {
    desktop.overview_corners = corners;
    desktop.workspace_groups = groups;
    desktop.rules = [
      {
        app_id = "org.example.Terminal";
        output = "DP-1";
        workspace = "new";
        floating = true;
      }
      {
        app_id = "org.example.terminal";
        floating = true;
      }
    ];
    # Placement and appearance may independently match the same client.
    scene.window = {
      radius = 9;
      rules = [
        {
          app_id = "org.example.Terminal";
          radius = 0;
          ring = 255;
          shadow = 12;
          opacity = 1;
          inactive_dim = 32;
          preview_dim = 48;
          backdrop_dim = 64;
          shadow_alpha = 80;
        }
        {
          app_id = "org.example.terminal";
          opacity = 255;
        }
      ];
    };
  };
  clearPlacement = file {
    include = [ "placement.toml" ];
    desktop.overview_corners = { };
    desktop.workspace_groups = { };
    desktop.rules = [ ];
    scene.window.rules = [ ];
  };

  touchProfile = file {
    touchscreens."USB Touch Panel".output = "Virtual-1";
    touchscreens."pci-0000:00:14.0-usb-0:2:1.0".output = "DP-2";
    tablets."USB Pen 1.0".output = "Virtual-1";
    tablets."pci-0000:00:14.0-usb-0:2:1.0".target = "active-output";
    tablets.Stylus.target = "focused-window";
  };
  x11Profile = file { desktop.xwayland = true; };
  readerProfile = file {
    desktop.screen_reader = true;
    desktop.ipc_pick = true;
    desktop.ipc_pick_color = true;
  };
  stopBinding = overrides: {
    keyboard.bindings = [
      (
        {
          code = 31;
          modifiers = [
            "super"
            "shift"
          ];
          action = "stop-sharing";
        }
        // overrides
      )
    ];
  };
  switchBinding = {
    code = 31;
    modifiers = [
      "super"
      "ctrl"
      "shift"
    ];
    action = "switch-sharing";
  };
  stopGlobal = {
    code = 31;
    action = "stop-global-shortcuts";
  };
  talk = {
    code = 32;
    modifiers = [ "super" ];
    action = "global-shortcut";
    app_id = "org.example.App";
    name = "talk";
  };
  globalKeys = {
    desktop.global_shortcuts = true;
    keyboard.bindings = [ stopGlobal ];
    keyboard.extra_bindings = [ talk ];
  };
  assist = {
    code = 21;
    modifiers = [ "super" ];
    action = "assist-window";
    app_id = "org.yambaru.AssistTest";
    command = [ "/etc/session-test/assist-probe" ];
  };
  assistProfile = file {
    desktop.screencast = false;
    desktop.global_shortcuts = false;
    keyboard.extra_bindings = [ assist ];
  };
  replaceTerminal = {
    code = 21;
    action = "replace-terminal";
    app_id = "org.example.Terminal";
    command = [
      "editor"
      ""
      "literal; $HOME"
    ];
  };
  terminalProfile = file {
    keyboard.bindings = [
      enterMode
      (replaceTerminal // { cooldown_ms = 100; })
    ];
    keyboard.modes.Arrange = [ replaceTerminal ];
  };
  globalProfile = file globalKeys;
  globalConflict = file (
    lib.recursiveUpdate globalKeys {
      keyboard.bindings = [
        stopGlobal
        (talk // { name = "mute"; })
      ];
    }
  );
  castProfile = file {
    desktop.screencast = true;
    keyboard.bindings = (stopBinding { }).keyboard.bindings ++ [ switchBinding ];
  };
  movePrevious = {
    code = 104;
    modifiers = [
      "super"
      "ctrl"
    ];
    action = "move-to-previous-workspace";
    cooldown_ms = 150;
  };
  moveNext = movePrevious // {
    code = 109;
    action = "move-to-next-workspace";
    trigger = "press";
  };
  moveProfile = file {
    keyboard.extra_bindings = [
      movePrevious
      moveNext
    ];
  };
  clearMoves = file {
    include = [ "moves.toml" ];
    keyboard.extra_bindings = [ ];
  };
  maximize = {
    code = 33;
    modifiers = [ "super" ];
    action = "toggle-maximized";
    cooldown_ms = 150;
  };
  fullscreen = {
    symbol = "comma";
    modifiers = [ "super" ];
    action = "toggle-fullscreen";
    trigger = "press";
  };
  simulated = {
    symbol = "f";
    modifiers = [
      "super"
      "ctrl"
    ];
    action = "toggle-simulated-fullscreen";
    cooldown_ms = 175;
  };
  shiftedF = simulated // {
    modifiers = [
      "super"
      "shift"
    ];
  };
  floating = {
    symbol = "space";
    modifiers = [
      "super"
      "ctrl"
    ];
    action = "toggle-floating";
    cooldown_ms = 250;
  };
  alwaysOnTop = {
    symbol = "t";
    modifiers = [
      "super"
      "ctrl"
    ];
    action = "toggle-always-on-top";
    cooldown_ms = 225;
  };
  sticky = {
    code = 20;
    modifiers = [
      "super"
      "ctrl"
      "shift"
    ];
    action = "toggle-sticky";
    cooldown_ms = 200;
  };
  extraKey =
    action: key: modifiers:
    file {
      keyboard.extra_bindings = [
        (
          key
          // {
            inherit action modifiers;
          }
        )
      ];
    };
  shortcutHelp = {
    code = 59;
    modifiers = [ "super" ];
    action = "shortcut-help";
    label = "Aide clavier";
  };
  helpKey = extraKey shortcutHelp.action { symbol = "F1"; };
  labeled = file {
    keyboard.bindings = [ shortcutHelp ];
    keyboard.extra_bindings = [
      {
        symbol = "Return";
        action = "spawn";
        command = [ "foot" ];
        trigger = "release";
        label = lib.concatStrings (lib.replicate 48 "é");
      }
    ];
  };
  topCode = extraKey alwaysOnTop.action { code = 20; };
  topSymbol = extraKey alwaysOnTop.action { symbol = "t"; };
  stickyCode = extraKey sticky.action { code = 20; };
  stickySymbol = extraKey sticky.action { symbol = "t"; };
  superShift = [
    "super"
    "shift"
  ];
  superCtrl = [
    "super"
    "ctrl"
  ];
  vertical = {
    code = 47;
    modifiers = superCtrl;
    action = "toggle-vertical";
    cooldown_ms = 100;
  };
  verticalCode = extraKey vertical.action { code = 47; };
  verticalSymbol = extraKey vertical.action { symbol = "v"; };
  grid = {
    code = 34;
    modifiers = [
      "super"
      "ctrl"
    ];
    action = "toggle-grid";
    cooldown_ms = 100;
  };
  monocle = {
    code = 50;
    modifiers = [
      "super"
      "ctrl"
    ];
    action = "toggle-monocle";
    cooldown_ms = 125;
  };
  deck = {
    code = 32;
    modifiers = superCtrl;
    action = "toggle-deck";
    cooldown_ms = 150;
  };
  toggleSplit = {
    code = 48;
    modifiers = [ "alt" ];
    action = "toggle-split";
    cooldown_ms = 150;
  };
  rotateSplit = {
    symbol = "b";
    modifiers = [
      "alt"
      "shift"
    ];
    action = "rotate-split";
  };
  cycleSplit = {
    code = 48;
    modifiers = [
      "alt"
      "ctrl"
    ];
    action = "cycle-split";
  };
  increaseMasterCount = {
    code = 60;
    action = "increase-master-count";
    cooldown_ms = 150;
  };
  decreaseMasterCount = {
    code = 61;
    action = "decrease-master-count";
  };
  cycleMasterWidth = {
    code = 62;
    action = "cycle-master-width";
  };
  bCode = extraKey toggleSplit.action { code = 48; };
  bSymbol = extraKey rotateSplit.action { symbol = "b"; };
  windowSwitches = [
    {
      code = 36;
      modifiers = [ "alt" ];
      action = "switch-window";
    }
    {
      code = 36;
      modifiers = [
        "alt"
        "ctrl"
      ];
      action = "switch-window-workspace";
    }
    {
      code = 36;
      modifiers = [
        "alt"
        "super"
      ];
      action = "switch-window-output";
    }
    {
      symbol = "j";
      modifiers = [
        "alt"
        "shift"
      ];
      action = "switch-window-app";
    }
  ];
  recentTab = extraKey "switch-window" { code = 15; };
  recentGrave = extraKey "switch-window-app" { symbol = "grave"; };
  spareAlt = [
    "alt"
    "ctrl"
    "super"
  ];
  stackLeft = {
    code = 26;
    modifiers = superCtrl;
    action = "stack-left";
    cooldown_ms = 150;
  };
  unstack = {
    symbol = "bracketright";
    modifiers = superCtrl;
    action = "unstack";
    trigger = "press";
  };
  toggleTabs = {
    symbol = "Tab";
    modifiers = superCtrl;
    action = "toggle-tabs";
    cooldown_ms = 150;
  };
  leftCode = extraKey stackLeft.action { code = 26; };
  leftSymbol = extraKey stackLeft.action { symbol = "bracketleft"; };
  rightCode = extraKey unstack.action { code = 27; };
  rightSymbol = extraKey unstack.action { symbol = "bracketright"; };
  tabCode = extraKey toggleTabs.action { code = 15; };
  tabSymbol = extraKey toggleTabs.action { symbol = "Tab"; };
  cycleWidth = {
    code = 19;
    modifiers = [ "alt" ];
    action = "cycle-width";
    cooldown_ms = 150;
  };
  toggleFit = {
    symbol = "w";
    modifiers = [ "alt" ];
    action = "toggle-fit";
    trigger = "press";
  };
  cycleHeight = {
    symbol = "r";
    modifiers = [
      "alt"
      "shift"
    ];
    action = "cycle-height";
  };
  resetHeight = {
    code = 19;
    modifiers = [
      "alt"
      "ctrl"
    ];
    action = "reset-height";
  };
  sizing = file {
    keyboard.extra_bindings = [
      cycleWidth
      toggleFit
      cycleHeight
      resetHeight
    ];
  };
  rCode = extraKey cycleWidth.action { code = 19; };
  rSymbol = extraKey cycleWidth.action { symbol = "r"; };
  wCode = extraKey toggleFit.action { code = 17; };
  wSymbol = extraKey toggleFit.action { symbol = "w"; };
  superG = [
    {
      code = 34;
      modifiers = [ "super" ];
      action = "overview";
    }
  ];
  minimize = {
    code = 49;
    modifiers = [
      "super"
      "ctrl"
    ];
    action = "minimize";
    cooldown_ms = 150;
  };
  restore = {
    code = 49;
    modifiers = [
      "super"
      "ctrl"
      "shift"
    ];
    action = "restore-minimized";
    trigger = "press";
    cooldown_ms = 200;
  };
  scratchWorkspace = {
    symbol = "s";
    action = "toggle-scratch-workspace";
    label = "Temporary workspace";
  };
  stash = {
    code = 13;
    modifiers = superShift;
    action = "stash";
    cooldown_ms = 200;
  };
  toggleScratchpad = {
    symbol = "equal";
    modifiers = [ "super" ];
    action = "toggle-scratchpad";
    trigger = "press";
  };
  cycleScratchpad = {
    code = 13;
    modifiers = superCtrl;
    action = "cycle-scratchpad";
    cooldown_ms = 100;
  };
  notes = {
    code = 49;
    modifiers = [ "super" ];
    action = "scratchpad";
    name = "Notes_1.x-y";
    command = [
      "foot"
      "--app-id=notes"
    ];
  };
  alias = notes // {
    code = 50;
  };
  conflict = alias // {
    command = [ "foot" ];
  };
  scratchpadBindings = [
    stash
    toggleScratchpad
    cycleScratchpad
    notes
  ];
  tag = {
    code = 20;
    modifiers = [
      "super"
      "ctrl"
    ];
    action = "toggle-window-tag";
    name = "Project.A";
  };
  subscription = tag // {
    modifiers = tag.modifiers ++ [ "shift" ];
    action = "toggle-workspace-subscription";
  };
  namedProfile = file {
    keyboard.extra_bindings = [
      notes
      tag
      subscription
    ];
  };
  enterMode = {
    code = 32;
    modifiers = [ "super" ];
    action = "enter-mode";
    name = "Arrange";
  };
  modeGrid = {
    code = 34;
    action = "toggle-grid";
    label = "Grid layout";
  };
  zoomIn = {
    symbol = "F2";
    modifiers = [ "super" ];
    action = "zoom-in";
  };
  zoomOut = {
    code = 61;
    modifiers = [ "super" ];
    action = "zoom-out";
  };
  resetZoom = {
    code = 62;
    modifiers = [ "super" ];
    action = "reset-zoom";
  };
  zoomBindings = [
    zoomIn
    zoomOut
    resetZoom
  ];
  modeKeys = {
    extra_bindings = [
      enterMode
      resetZoom
    ];
    modes.Arrange = [
      modeGrid
      {
        symbol = "d";
        action = "toggle-deck";
      }
      scratchWorkspace
      {
        symbol = "m";
        action = "enter-mode";
        name = "More";
      }
    ];
    modes.More = [
      {
        symbol = "f";
        action = "toggle-floating";
      }
    ]
    ++ zoomBindings;
  };
  modeProfile = file { keyboard = modeKeys; };
  modeOnlyZoom = {
    keyboard = modeKeys // {
      extra_bindings = [ enterMode ];
    };
  };
  inheritedZoom = modeOnlyZoom // {
    include = [ "zoom-out.toml" ];
  };
  modeWith =
    rows:
    file {
      keyboard = modeKeys // {
        modes.Arrange = rows;
      };
    };
  modeMinimize =
    bindings:
    file {
      keyboard = {
        inherit bindings;
        extra_bindings = [ enterMode ];
        modes.Arrange = [
          {
            code = 34;
            action = "minimize";
          }
          (removeAttrs restore [ "cooldown_ms" ])
        ];
      };
    };
  modeCount = n: {
    keyboard.modes = lib.genAttrs (map toString (lib.range 1 n)) (_: [ modeGrid ]);
  };
  inheritedNotes =
    binding:
    file {
      include = [ "notes.toml" ];
      keyboard.bindings = [
        stash
        toggleScratchpad
        binding
      ];
    };
  minusCode = extraKey cycleScratchpad.action { code = 12; };
  minusSymbol = extraKey stash.action { symbol = "minus"; };
  inheritedToggle = {
    include = [ "toggle.toml" ];
    keyboard.bindings = [ stash ];
  };
  presentation = {
    code = 23;
    modifiers = [
      "super"
      "shift"
    ];
    action = "toggle-presentation";
  };
  picker = {
    code = 99;
    modifiers = [ "shift" ];
    action = "screenshot";
  };
  screenshot = {
    code = 99;
    action = "screenshot-output";
  };
  screenshotWindow = {
    code = 99;
    modifiers = [ "ctrl" ];
    action = "screenshot-window";
  };
  pressActions = [
    maximize
    fullscreen
    simulated
    floating
    alwaysOnTop
    sticky
    vertical
    grid
    monocle
    deck
    toggleSplit
    rotateSplit
    cycleSplit
    increaseMasterCount
    decreaseMasterCount
    cycleMasterWidth
    stackLeft
    unstack
    toggleTabs
    cycleWidth
    toggleFit
    cycleHeight
    resetHeight
    minimize
    restore
    stash
    toggleScratchpad
    cycleScratchpad
    presentation
    picker
    screenshot
    screenshotWindow
  ]
  ++ zoomBindings
  ++ windowSwitches;
  remapped = file { keyboard.bindings = pressActions; };
  spaceKey =
    modifier:
    file {
      keyboard.extra_bindings = [
        (
          floating
          // {
            modifiers = [
              "super"
              modifier
            ];
          }
        )
      ];
    };
  commaKey =
    binding: second:
    file {
      keyboard.layouts = [
        "us"
        second
      ];
      # French AZERTY puts comma on physical M.
      keyboard.extra_bindings = [ binding ];
    };
  shiftedComma = fullscreen // {
    modifiers = [
      "super"
      "shift"
    ];
  };
  extraStop = file {
    desktop.screencast = true;
    keyboard.bindings = [ ];
    keyboard.extra_bindings = (stopBinding { }).keyboard.bindings ++ [ switchBinding ];
  };
  inheritedStop = {
    include = [ "extra-stop.toml" ];
    desktop.screencast = true;
    keyboard.bindings = [ ];
  };
  pageKey =
    modifier:
    file {
      keyboard.extra_bindings = [
        {
          symbol = "Page_Up";
          modifiers = [
            "super"
            modifier
          ];
          action = "overview";
        }
      ];
    };
  layoutKeys =
    second:
    file {
      keyboard = {
        layouts = [
          "us"
          second
        ];
        # Physical Y on US produces z on the second layout.
        bindings = [
          {
            code = 21;
            modifiers = [ "super" ];
            action = "lock";
          }
        ];
        extra_bindings = [
          {
            symbol = "z";
            modifiers = [ "super" ];
            action = "move-to-next-workspace";
          }
        ];
      };
    };
  disableCast = file {
    include = [ "sharing.toml" ];
    desktop.screencast = false;
  };

  portalPython = pkgs.python3.withPackages (p: [
    p.evdev
    p.pygobject3
  ]);
  # Only the ordinary guest consumer needs the PipeWire GStreamer source.
  castPython =
    let
      gst = [
        pkgs.gst_all_1.gstreamer.out
        pkgs.gst_all_1.gst-plugins-base
      ];
      typelibs = lib.makeSearchPath "lib/girepository-1.0" ([ pkgs.glib.out ] ++ gst);
      plugins = lib.makeSearchPath "lib/gstreamer-1.0" (gst ++ [ pkgs.pipewire ]);
    in
    pkgs.writeShellScript "cast-python" ''
      export GI_TYPELIB_PATH=${typelibs}
      export GST_PLUGIN_SYSTEM_PATH_1_0=${plugins}
      exec ${portalPython}/bin/python "$@"
    '';

  shortcutPython =
    let
      typelibs = lib.makeSearchPath "lib/girepository-1.0" (
        map lib.getLib [
          pkgs.glib
          pkgs.gobject-introspection
          pkgs.gtk3
          pkgs.pango
          pkgs.harfbuzz
          pkgs.gdk-pixbuf
          pkgs.at-spi2-core
        ]
      );
    in
    pkgs.writeShellScript "shortcuts-python" ''
      export GI_TYPELIB_PATH=${typelibs}
      exec ${portalPython}/bin/python "$@"
    '';

  shortcutsVm =
    sessionName: params:
    sessionVm
      {
        inherit sessionName;
        signalPolicy = "sdr";
        sessionTest = ./shortcuts.py;
        sessionLog = false;
      }
      {
        imports = [ castServices ];
        boot.kernelParams = [ "yambaru.shortcuts-test=1" ] ++ params;
        environment.systemPackages = [
          (pkgs.makeDesktopItem {
            name = "org.yambaru.ShortcutTest";
            desktopName = "Shortcut test";
            exec = "/etc/session-test/shortcuts-python /etc/session-test/shortcuts-guest --app";
          })
        ];
        environment.etc = {
          "session-test/shortcuts-guest".source = ./shortcuts.py;
          "session-test/shortcuts-python".source = shortcutPython;
        };
        virtualisation = offline;
      };

  monitor = pkgs.runCommand "linear-display.icc" { } ''
    ${pkgs.python3}/bin/python ${./monitor.py} > "$out"
  '';

  castVm =
    sessionName: params:
    sessionVm
      {
        inherit sessionName;
        signalPolicy = if builtins.elem "yambaru.switch-outputs=1" params then "sdr" else "hdr";
        sessionTest = ./cast.py;
        sessionLog = false;
      }
      {
        imports = [ castServices ];
        boot.kernelParams = [ "yambaru.cast-test=1" ] ++ params;
        environment.etc = {
          "session-test/cast-guest".source = ./cast.py;
          "session-test/cast-python".source = castPython;
          "session-test/linear-display.icc".source = monitor;
        };
        virtualisation = offline;
      };

  assistProbe =
    pkgs.runCommandCC "yambaru-assist-probe"
      {
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [ pkgs.wayland ];
      }
      ''
        $CC -std=c11 -Wall -Wextra -Werror ${./assist.c} \
          $(pkg-config --cflags --libs wayland-client) -o "$out"
      '';

  dropClient =
    pkgs.runCommandCC "yambaru-drop"
      {
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.gtk3
          pkgs.libx11
        ];
      }
      ''
        mkdir -p "$out/bin"
        $CC -std=c11 -Wall -Wextra -Werror ${./drag.c} \
          $(pkg-config --cflags --libs gtk+-3.0 x11) -o "$out/bin/yambaru-drop"
      '';

  listener =
    pkgs.runCommandCC "yambaru-listen"
      {
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.at-spi2-core
          pkgs.glib
        ];
      }
      ''
        mkdir -p "$out/bin"
        $CC -std=c11 -Wall -Wextra -Werror ${./listen.c} \
          $(pkg-config --cflags --libs atspi-2 glib-2.0 gobject-2.0) -o "$out/bin/yambaru-listen"
      '';

  announcementBus = {
    services.dbus.enable = true;
    services.gnome.at-spi2-core.enable = true;
    environment.systemPackages = [ listener ];
  };

  entry = "share/wayland-sessions/yambaru.desktop";
  offline = {
    vlans = [ ];
    qemu.networkingOptions = lib.mkForce [ "-nic none" ];
  };
  sessionVm =
    {
      sessionName,
      sessionTest,
      lock ? false,
      signalPolicy ? "sdr",
      sessionLog ? true,
    }:
    extra:
    import ../vm {
      inherit
        pkgs
        yambaru
        libinput
        clients
        sessionName
        sessionTest
        lock
        sessionLog
        signalPolicy
        ;
      desktop = true;
      sessionModule =
        { config, ... }:
        {
          imports = [
            nixosModule
            extra
          ];
          programs.yambaru.enable = true;
          services.displayManager.enable = true;
          # Session registration disables the default tty1 getty, but no greeter runs here.
          systemd.targets.getty.wants = [ "autovt@tty1.service" ];
          # Exec takes no test arguments. Leave only VKMS for normal DRM discovery.
          virtualisation.qemu.options = [ "-vga none" ];
          environment.etc."session-test/yambaru.desktop".source =
            "${config.services.displayManager.sessionData.desktops}/${entry}";
          environment.etc."session-test/swaylock".source = "${pkgs.swaylock}/bin/swaylock";
        };
    };
  dragVm =
    sessionName: params:
    sessionVm
      {
        inherit sessionName;
        sessionTest = ./x11_drag.py;
        sessionLog = false;
      }
      {
        boot.kernelParams = [ "yambaru.x11-drag-test=1" ] ++ params;
        environment.etc."session-test/x11-drag-guest".source = ./x11_drag.py;
        environment.systemPackages = [ dropClient ];
        virtualisation = offline;
      };

in
{
  yambaru-session =
    assert !off.programs.yambaru.enable;
    assert !on.programs.yambaru.portals.enable;
    assert on.xdg.portal.config == baseline.xdg.portal.config;
    assert on.xdg.portal.extraPortals == baseline.xdg.portal.extraPortals;
    assert lib.any (
      check: !check.assertion && lib.hasInfix "programs.yambaru.enable" check.message
    ) withoutDesktop.assertions;
    assert builtins.elem portal sharing.xdg.portal.extraPortals;
    assert
      sharing.xdg.portal.config.yambaru == {
        "org.freedesktop.impl.portal.ScreenCast" = "yambaru";
        "org.freedesktop.impl.portal.GlobalShortcuts" = "yambaru-shortcuts";
      };
    assert sharing.xdg.portal.config.common.default == "gtk";
    assert sharing.xdg.portal.config.niri.default == "gnome";
    assert sharing.services.displayManager.defaultSession == "niri";
    assert builtins.elem castPackage sharing.environment.systemPackages;
    assert !(builtins.elem yambaru sharing.environment.systemPackages);
    assert lib.remove castSession (sessions sharing) == sessions off;
    assert lib.count (pkg: pkg == castSession) (sessions sharing) == 1;
    # An existing desktop may already supply swaylock's PAM policy.
    assert hasLockerPam off == hasLockerPam baseline;
    assert hasLockerPam on;
    assert !(builtins.elem session (sessions off));
    assert !(builtins.elem yambaru off.environment.systemPackages);
    assert !(builtins.elem session off.environment.systemPackages);
    assert !(builtins.elem "yambaru" off.services.displayManager.sessionData.sessionNames);
    assert on.programs.yambaru.package == yambaru;
    assert builtins.elem yambaru on.environment.systemPackages;
    assert builtins.elem session on.environment.systemPackages;
    assert builtins.elem "niri" on.services.displayManager.sessionData.sessionNames;
    assert builtins.elem "yambaru" on.services.displayManager.sessionData.sessionNames;
    assert lib.count (pkg: pkg == session) (sessions on) == 1;
    assert lib.remove session (sessions on) == sessions off;
    assert on.services.displayManager.defaultSession == "niri";
    assert !on.services.displayManager.autoLogin.enable;
    assert session.providedSessions == [ "yambaru" ];
    assert !disabled.wayland.windowManager.yambaru.enable;
    assert disabled.home.packages == [ ];
    assert !(disabled ? xdg.configFile."yambaru/config.toml");
    assert
      bare.home.packages == [
        yambaru
        session
      ];
    assert !(bare ? xdg.configFile."yambaru/config.toml");
    assert systemInstall.home.packages == [ ];
    assert systemInstall ? xdg.configFile."yambaru/config.toml";
    assert rejected { version = 2; };
    assert rejected { include = [ " " ]; };
    assert rejected { outputs."DP-1 ".mode = "auto"; };
    assert rejected { pads." ".tap = false; };
    assert rejected { mice."".left_handed = false; };
    assert rejected { touchscreens." ".output = "Virtual-1"; };
    assert rejected { touchscreens.Panel = { }; };
    assert rejected { touchscreens.Panel.output = ""; };
    assert rejected { touchscreens.Panel.output = " DP-1"; };
    assert rejected { touchscreens.Panel.output = 1; };
    assert rejected {
      touchscreens.Panel = {
        output = "DP-1";
        rotation = 90;
      };
    };
    assert rejected { tablets." ".target = "active-output"; };
    assert rejected { tablets.${builtins.fromJSON ''"\u00a0"''}.target = "active-output"; };
    assert rejected { tablets.Pen.output = builtins.fromJSON ''"DP-1\u00a0"''; };
    assert rejected { tablets.Pen = { }; };
    assert rejected { tablets.Pen.output = ""; };
    assert rejected { tablets.Pen.output = "DP-1 "; };
    assert rejected { tablets.Pen.output = 1; };
    assert rejected { tablets.Pen.target = "DP-1"; };
    assert rejected { tablets.Pen.connector = "DP-1"; };
    assert rejected {
      tablets.Pen = lib.mkMerge [
        { output = "DP-1"; }
        { target = "focused-window"; }
      ];
    };
    assert rejected { outputs.DP-1.mode = "pq"; };
    assert rejected { outputs.DP-1.white_nits = 0; };
    assert rejected { outputs.DP-1.white_nits = 9091; };
    assert rejected { outputs.DP-1.direct_scanout = "true"; };
    assert rejected { outputs.DP-1.allow_tearing = "true"; };
    assert rejected { outputs.DP-1.allow_tearing = true; };
    assert rejected {
      include = [ "base.toml" ];
      outputs.DP-1 = {
        allow_tearing = true;
        direct_scanout = false;
      };
    };
    assert lib.all
      (
        vrr:
        rejected {
          outputs.DP-1 = {
            inherit vrr;
            allow_tearing = true;
            direct_scanout = true;
          };
        }
      )
      [
        "always"
        "fullscreen"
      ];
    assert rejected { outputs.DP-1.vrr = true; };
    assert rejected { outputs.DP-1.vrr = "auto"; };
    assert rejected { outputs.DP-1.mirror_of = 1; };
    assert rejected { outputs.DP-1.mirror_of = ""; };
    assert rejected { outputs.DP-1.mirror_of = "Panel "; };
    assert rejected { outputs.DP-1.mirror_of = lib.concatStrings (lib.replicate 128 "é"); };
    assert rejected { outputs.${lib.concatStrings (lib.replicate 128 "é")}.mirror_of = "Panel"; };
    assert rejected { outputs.DP-1.mirror_of = "DP-1"; };
    assert rejected {
      outputs.DP-1.mirror_of = "DP-2";
      outputs.DP-2.mirror_of = "Panel";
    };
    assert rejected { outputs.DP-1.mirror_private_apps = [ ]; };
    assert lib.all
      (
        settings:
        rejected {
          outputs.DP-1 = settings // {
            mirror_of = "Panel";
          };
        }
      )
      [
        { mirror_private_apps = "Chat"; }
        { mirror_private_apps = [ " Chat" ]; }
        { mirror_private_apps = [ "" ]; }
        { scale = 1.5; }
        { direct_scanout = true; }
        { vrr = "fullscreen"; }
      ];
    assert rejected { outputs.DP-1.temperature_kelvin = 1999; };
    assert rejected { outputs.DP-1.temperature_kelvin = 10001; };
    assert rejected { outputs.DP-1.temperature_kelvin = 4500.5; };
    assert rejected { outputs.DP-1.icc_profile = true; };
    assert rejected { outputs.DP-1.icc_profile = ""; };
    assert rejected { outputs.DP-1.icc_profile = "display.icc"; };
    assert rejected { outputs.DP-1.icc_profile = "~/display.icc"; };
    assert rejected { outputs.DP-1.icc_profile = "/" + builtins.substring 0 1 "é"; };
    assert rejected { outputs.DP-1.icc_profile = "/" + lib.concatStrings (lib.replicate 2048 "é"); };
    assert
      !(rejected { outputs.DP-1.icc_profile = "/x" + lib.concatStrings (lib.replicate 2047 "é"); });
    assert rejected { outputs.DP-1.scale = 1.001; };
    assert rejected { outputs.DP-1.rotation = 45; };
    assert rejected { outputs.DP-1.rotation = 90.0; };
    assert rejected { outputs.DP-1.rotation = "90"; };
    assert rejected {
      outputs.DP-1.timing = {
        width = 1280;
        height = 720;
      };
    };
    assert rejected {
      outputs.DP-1.timing = {
        width = 1280;
        height = 720;
        refresh_mhz = 0;
      };
    };
    assert rejected { desktop.autostart = [ [ " " ] ]; };
    assert rejected { desktop.shell = [ "waybar" ]; };
    assert rejected { desktop.shell = [ [ ] ]; };
    assert rejected { desktop.shell = [ [ " " ] ]; };
    assert rejected { desktop.shell = lib.replicate 9 [ "mako" ]; };
    assert rejected { desktop.clipboard_manager = "/opt/bin/manager"; };
    assert rejected { desktop.clipboard_manager = [ "manager" ]; };
    assert rejected { desktop.clipboard_manager = [ [ "/opt/bin/manager" ] ]; };
    assert !(rejected (cornerMap 64));
    assert rejected (cornerMap 65);
    assert rejected { desktop.overview_corners."DP-1 " = [ "top-left" ]; };
    assert rejected { desktop.overview_corners.DP-1 = "top-left"; };
    assert rejected { desktop.overview_corners.DP-1 = [ ]; };
    assert rejected { desktop.overview_corners.DP-1 = [ "left" ]; };
    assert rejected { desktop.overview_corners.DP-1 = lib.replicate 2 "top-right"; };
    assert !(rejected (groupMap 63));
    assert rejected (groupMap 64);
    assert !(rejected { desktop.workspace_groups.${longestSelector} = longestSelector; });
    assert !(rejected { desktop.workspace_groups."部屋-1" = builtins.fromJSON ''"\ud800\udc00"''; });
    assert rejected { desktop.workspace_groups = [ "Desk" ]; };
    assert rejected { desktop.workspace_groups.DP-1 = [ "Desk" ]; };
    assert rejected { desktop.workspace_groups.DP-1 = 1; };
    assert lib.all
      (
        text:
        rejected { desktop.workspace_groups.${text} = "Desk"; }
        && rejected { desktop.workspace_groups.DP-1 = text; }
      )
      [
        ""
        " leading"
        "foo\nbar"
        (builtins.fromJSON ''"control\u0081inside"'')
        (builtins.fromJSON ''"trailing\u00a0"'')
        (builtins.substring 0 1 "é")
        (builtins.substring 1 1 "é")
        (builtins.substring 0 2 "部")
        (builtins.substring 0 3 (builtins.fromJSON ''"\ud800\udc00"''))
        (longestSelector + "x")
      ];
    assert !(rejected (placementList 64));
    assert rejected (placementList 65);
    assert rejected {
      desktop.rules = [
        {
          app_id = builtins.fromJSON ''"org.example.Terminal\u00a0"'';
          floating = true;
        }
      ];
    };
    assert rejected {
      desktop.rules = [
        {
          app_id = "org.example.Terminal";
          floating = false;
        }
      ];
    };
    assert rejected {
      desktop.rules = lib.replicate 2 {
        app_id = "org.example.Terminal";
        workspace = "new";
      };
    };
    assert !(rejected (appearanceList 64));
    assert rejected (appearanceList 65);
    assert rejected {
      scene.window.rules = [
        {
          app_id = "org.example.Terminal";
          opacity = 200;
        }
        {
          app_id = "org.example.Terminal";
          radius = 12;
        }
      ];
    };
    assert lib.all
      (
        app_id:
        rejected {
          scene.window.rules = [
            {
              inherit app_id;
              ring = 1;
            }
          ];
        }
      )
      [
        ""
        " leading"
        "foo\nbar"
        (builtins.fromJSON ''"trailing\u00a0"'')
        (lib.concatStrings (lib.replicate 128 "é"))
      ];
    assert lib.all
      (fields: rejected { scene.window.rules = [ ({ app_id = "org.example.Terminal"; } // fields) ]; })
      [
        { }
        { opacity = 0; }
        { radius = -1; }
        { shadow_alpha = 256; }
        {
          ring = 1;
          motion.reduced = true;
        }
      ];
    assert lib.all (
      binding: rejected { keyboard.extra_bindings = [ (binding // { modifiers = [ "ctrl" ]; }) ]; }
    ) windowSwitches;
    assert lib.all
      (
        fields:
        rejected {
          keyboard.bindings = [
            (
              {
                code = 3;
                action = "move-column-to-workspace";
              }
              // fields
            )
          ];
        }
      )
      [
        { }
        { workspace = 0; }
        { workspace = 65536; }
        {
          workspace = 2;
          trigger = "repeat";
        }
      ];
    assert
      !(rejected {
        keyboard.bindings = [
          {
            code = 3;
            action = "focus-workspace";
            workspace = 2;
          }
        ];
      });
    assert lib.all (fields: rejected { keyboard.extra_bindings = [ (shortcutHelp // fields) ]; }) [
      { workspace = 2; }
      { name = "notes"; }
      { command = [ "foot" ]; }
      { label = ""; }
      { label = " leading"; }
      { label = builtins.fromJSON ''"trailing\u00a0"''; }
      { label = "line\nbreak"; }
      { label = builtins.fromJSON ''"control\u0081inside"''; }
      { label = (lib.concatStrings (lib.replicate 48 "é")) + "x"; }
    ];
    assert !(rejected (modeCount 32));
    assert rejected (modeCount 33);
    assert !(rejected { keyboard.modes.Arrange = lib.replicate 64 modeGrid; });
    assert rejected { keyboard.modes.Arrange = lib.replicate 65 modeGrid; };
    assert rejected { keyboard.modes.Arrange = [ ]; };
    assert rejected { keyboard.modes.Arrange = modeGrid; };
    assert lib.all
      (
        name:
        rejected { keyboard.modes.${name} = [ modeGrid ]; }
        && rejected { keyboard.extra_bindings = [ (enterMode // { inherit name; }) ]; }
      )
      [
        ""
        "bad.name"
        "mémo"
        (lib.concatStrings (lib.replicate 33 "a"))
      ];
    assert rejected { keyboard.bindings = [ (removeAttrs enterMode [ "name" ]) ]; };
    assert lib.all
      (
        fields:
        rejected { keyboard.extra_bindings = [ (enterMode // fields) ]; }
        && rejected {
          keyboard.modes.Arrange = [
            (
              {
                code = 34;
                action = "focus-left";
              }
              // fields
            )
          ];
        }
      )
      [
        { trigger = "release"; }
        { trigger = "repeat"; }
        { cooldown_ms = 1; }
        { command = [ "foot" ]; }
      ];
    assert lib.all (binding: rejected { keyboard.modes.Arrange = [ binding ]; }) windowSwitches;
    assert rejected { desktop.drm_lease = "true"; };
    assert rejected { desktop.drm_lease = 1; };
    assert rejected { desktop.ipc_reload = "true"; };
    assert rejected { desktop.ipc_reload = 1; };
    assert rejected { desktop.ipc_pick = "true"; };
    assert rejected { desktop.ipc_pick_color = 1; };
    assert rejected { desktop.show_fps = "true"; };
    assert !(rejected { desktop.show_fps = true; });
    assert !(rejected { desktop.render_node = "/dev/dri/renderD128"; });
    assert lib.all (node: rejected { desktop.render_node = node; }) [
      128
      "/dev/dri/card0"
      "/dev/dri/./renderD128"
      "/dev/dri/renderD0128"
      "/dev/dri/renderD127"
      "/dev/dri/renderD192"
      "/dev/dri/renderD128 "
    ];
    assert rejected { desktop.xwayland = "true"; };
    assert rejected { desktop.screen_reader = "true"; };
    assert rejected { keyboard.bindings = [ zoomIn ]; };
    assert rejected { keyboard.extra_bindings = [ zoomIn ]; };
    assert rejected modeOnlyZoom;
    assert rejected (lib.recursiveUpdate inheritedZoom { keyboard.bindings = [ ]; });
    assert
      !(rejected {
        keyboard.bindings = [ zoomIn ];
        keyboard.extra_bindings = [ zoomOut ];
      });
    assert lib.all (
      binding:
      lib.all
        (
          fields:
          let
            invalid = [ (binding // fields) ] ++ lib.optional (binding == zoomIn) resetZoom;
          in
          rejected { keyboard.bindings = invalid; } && rejected { keyboard.extra_bindings = invalid; }
        )
        [
          { name = "Display"; }
          { app_id = "notes"; }
          { command = [ "foot" ]; }
          { workspace = 1; }
          { trigger = "release"; }
          { trigger = "repeat"; }
        ]
    ) zoomBindings;
    assert rejected { keyboard.modes.Arrange = [ (replaceTerminal // { cooldown_ms = 1; }) ]; };
    assert lib.all
      (
        binding:
        rejected { keyboard.extra_bindings = [ binding ]; }
        && rejected { keyboard.modes.Arrange = [ binding ]; }
      )
      [
        (removeAttrs replaceTerminal [ "app_id" ])
        (removeAttrs replaceTerminal [ "command" ])
        (replaceTerminal // { app_id = ""; })
        (replaceTerminal // { app_id = "org.example.*"; })
        (replaceTerminal // { command = [ ]; })
        (replaceTerminal // { command = [ " " ]; })
        (replaceTerminal // { command = "editor"; })
        (replaceTerminal // { name = "notes"; })
        (replaceTerminal // { workspace = 1; })
        (replaceTerminal // { trigger = "release"; })
        (replaceTerminal // { trigger = "repeat"; })
      ];
    assert rejected { keyboard.modes.Arrange = [ assist ]; };
    assert lib.all (binding: rejected { keyboard.extra_bindings = [ binding ]; }) [
      (removeAttrs assist [ "app_id" ])
      (removeAttrs assist [ "command" ])
      (removeAttrs assist [ "modifiers" ])
      (assist // { modifiers = [ "ctrl" ]; })
      (assist // { command = [ "relative" ]; })
      (assist // { app_id = "org/example"; })
      (assist // { trigger = "release"; })
      (assist // { trigger = "repeat"; })
      (assist // { cooldown_ms = 1; })
    ];
    assert rejected { desktop.global_shortcuts = true; };
    assert rejected { keyboard.bindings = [ stopGlobal ]; };
    assert rejected (lib.recursiveUpdate globalKeys { desktop.global_shortcuts = false; });
    assert rejected (lib.recursiveUpdate globalKeys { keyboard.bindings = [ ]; });
    assert !(rejected (lib.recursiveUpdate globalKeys { keyboard.extra_bindings = [ ]; }));
    assert lib.all
      (
        binding:
        rejected (lib.recursiveUpdate globalKeys { keyboard.modes.Arrange = [ binding ]; })
        && rejected (
          lib.recursiveUpdate globalKeys {
            keyboard.extra_bindings = [
              (
                binding
                // {
                  code = 33;
                  cooldown_ms = 1;
                }
              )
            ];
          }
        )
        && rejected (
          lib.recursiveUpdate globalKeys {
            keyboard.extra_bindings = [
              (
                binding
                // {
                  code = 33;
                  trigger = "release";
                }
              )
            ];
          }
        )
      )
      [
        stopGlobal
        talk
      ];
    assert lib.all
      (binding: rejected (lib.recursiveUpdate globalKeys { keyboard.extra_bindings = [ binding ]; }))
      [
        (removeAttrs talk [ "app_id" ])
        (removeAttrs talk [ "name" ])
        (removeAttrs talk [ "modifiers" ])
        (talk // { app_id = "org/example"; })
        (talk // { name = "bad name"; })
        (stopGlobal // { app_id = talk.app_id; })
        (stopGlobal // { name = talk.name; })
      ];
    assert rejected (
      lib.recursiveUpdate globalKeys {
        keyboard.extra_bindings = [
          talk
          (talk // { code = 33; })
        ];
      }
    );
    assert rejected { desktop.screencast = "true"; };
    assert !(rejected { desktop.screencast = true; });
    assert rejected {
      desktop.screencast = true;
      keyboard.bindings = [ ];
    };
    assert rejected {
      desktop.screencast = true;
      keyboard.bindings = [ switchBinding ];
    };
    assert rejected (stopBinding {
      trigger = "release";
    });
    assert rejected (stopBinding {
      trigger = "repeat";
    });
    assert rejected (stopBinding {
      cooldown_ms = 1;
    });
    assert rejected (stopBinding {
      command = [ "foot" ];
    });
    assert rejected {
      desktop.screencast = true;
      keyboard.bindings = [ movePrevious ];
      keyboard.extra_bindings = [ moveNext ];
    };
    assert rejected (lib.recursiveUpdate inheritedStop { keyboard.extra_bindings = [ ]; });
    assert !(rejected { keyboard.extra_bindings = [ minimize ]; });
    assert !(rejected { keyboard.bindings = [ restore ]; });
    assert
      !(rejected {
        keyboard.bindings = [ minimize ];
        keyboard.extra_bindings = [ restore ];
      });
    assert
      !(rejected {
        include = [ "shortcuts.toml" ];
        keyboard.bindings = [ minimize ];
      });
    assert rejected { keyboard.bindings = [ minimize ]; };
    assert rejected {
      keyboard.bindings = [ ];
      keyboard.extra_bindings = [ minimize ];
    };
    assert rejected {
      include = [ "shortcuts.toml" ];
      keyboard.bindings = [ minimize ];
      keyboard.extra_bindings = [ ];
    };
    assert lib.all (
      binding:
      !(rejected { keyboard.extra_bindings = [ binding ]; })
      && rejected { keyboard.bindings = [ binding ]; }
      && rejected {
        keyboard.bindings = [ ];
        keyboard.extra_bindings = [ binding ];
      }
    ) scratchpadBindings;
    assert lib.all (args: rejected { keyboard.bindings = [ (scratchWorkspace // args) ]; }) [
      { name = "notes"; }
      { command = [ "foot" ]; }
      { app_id = "notes"; }
      { workspace = 2; }
    ];
    assert lib.all
      (binding: rejected { keyboard.bindings = [ (builtins.removeAttrs binding [ "name" ]) ]; })
      [
        tag
        subscription
      ];
    assert
      !(rejected {
        keyboard.bindings = [ stash ];
        keyboard.extra_bindings = [ toggleScratchpad ];
      });
    assert rejected {
      keyboard.bindings = [ stash ];
      keyboard.extra_bindings = [ cycleScratchpad ];
    };
    assert rejected {
      keyboard.bindings = [ cycleScratchpad ];
      keyboard.extra_bindings = [ toggleScratchpad ];
    };
    assert rejected (lib.recursiveUpdate inheritedToggle { keyboard.extra_bindings = [ ]; });
    assert lib.all (binding: rejected { keyboard.extra_bindings = [ binding ]; }) [
      (removeAttrs notes [ "name" ])
      (removeAttrs notes [ "command" ])
      (notes // { name = ""; })
      (notes // { name = "bad/name"; })
      (notes // { name = "mémo"; })
      (notes // { name = lib.concatStrings (lib.replicate 65 "a"); })
      (notes // { command = [ " " ]; })
      (notes // { action = "spawn"; })
      (stash // { inherit (notes) name; })
      (stash // { inherit (notes) command; })
    ];
    assert
      !(rejected {
        keyboard.bindings = scratchpadBindings;
        keyboard.extra_bindings = [
          alias
          (
            conflict
            // {
              code = 51;
              name = "notes_1.x-y";
            }
          )
        ];
      });
    assert rejected {
      keyboard.bindings = scratchpadBindings;
      keyboard.extra_bindings = [ conflict ];
    };
    assert rejected {
      keyboard.extra_bindings = [
        notes
        conflict
      ];
    };
    assert lib.all
      (
        trigger:
        rejected { keyboard.extra_bindings = [ (minimize // { inherit trigger; }) ]; }
        && rejected { keyboard.bindings = [ (restore // { inherit trigger; }) ]; }
        &&
          lib.all
            (
              binding:
              let
                invalid = binding // {
                  inherit trigger;
                };
              in
              rejected { keyboard.bindings = [ invalid ]; } && rejected { keyboard.extra_bindings = [ invalid ]; }
            )
            (
              [
                shortcutHelp
                vertical
                grid
                monocle
                deck
                scratchWorkspace
                toggleSplit
                rotateSplit
                cycleSplit
                increaseMasterCount
                decreaseMasterCount
                cycleMasterWidth
                stackLeft
                unstack
                toggleTabs
                cycleWidth
                toggleFit
                cycleHeight
                resetHeight
                simulated
                alwaysOnTop
                sticky
                tag
                subscription
              ]
              ++ windowSwitches
            )
        && lib.all (
          binding:
          let
            invalid = binding // {
              inherit trigger;
            };
          in
          rejected { keyboard.extra_bindings = [ invalid ]; }
          && rejected { keyboard.bindings = [ invalid ] ++ lib.remove binding scratchpadBindings; }
        ) scratchpadBindings
      )
      [
        "release"
        "repeat"
      ];
    assert rejected {
      keyboard.extra_bindings = (stopBinding { cooldown_ms = 1; }).keyboard.bindings;
    };
    assert rejected {
      keyboard.extra_bindings = [ (movePrevious // { symbol = "Page_Up"; }) ];
    };
    assert rejected {
      keyboard.extra_bindings = [ (moveNext // { action = "spawn"; }) ];
    };
    assert rejected {
      keyboard.bindings = [ (movePrevious // { trigger = "release"; }) ];
    };
    assert rejected {
      keyboard.extra_bindings = [ (moveNext // { trigger = "repeat"; }) ];
    };
    assert rejected {
      keyboard.bindings = [ (maximize // { trigger = "release"; }) ];
    };
    assert rejected {
      keyboard.extra_bindings = [ (fullscreen // { trigger = "repeat"; }) ];
    };
    assert rejected {
      keyboard.bindings = [ (floating // { trigger = "release"; }) ];
    };
    assert rejected {
      keyboard.extra_bindings = [ (presentation // { trigger = "repeat"; }) ];
    };
    assert rejected {
      keyboard.bindings = [ (presentation // { trigger = "release"; }) ];
    };
    assert rejected {
      keyboard.extra_bindings = [ (picker // { trigger = "repeat"; }) ];
    };
    assert rejected {
      keyboard.bindings = [ (screenshot // { trigger = "release"; }) ];
    };
    assert rejected {
      keyboard.extra_bindings = [ (screenshot // { trigger = "repeat"; }) ];
    };
    assert rejected {
      keyboard.bindings = [ (screenshotWindow // { trigger = "release"; }) ];
    };
    assert rejected {
      keyboard.extra_bindings = [ (floating // { trigger = "repeat"; }) ];
    };
    assert rejected { desktop.idle_lock_seconds = 0; };
    assert !(rejected { desktop.idle_lock_seconds = 1; });
    assert rejected { desktop.idle_lock_seconds = 86401; };
    assert rejected { desktop.lock_display_off_seconds = 0; };
    assert !(rejected { desktop.lock_display_off_seconds = 1; });
    assert rejected { desktop.lock_display_off_seconds = 86401; };
    assert !(rejected (lockBinding { }));
    assert rejected (lockBinding {
      trigger = "release";
    });
    assert rejected (lockBinding {
      trigger = "repeat";
    });
    assert rejected (lockBinding {
      cooldown_ms = 1;
    });
    assert rejected (lockBinding {
      command = [ "foot" ];
    });
    assert rejected {
      keyboard.bindings = [
        {
          code = 33;
          action = "spawn";
        }
      ];
    };
    pkgs.runCommand "yambaru-session" { } ''
      test -x ${session}/bin/yambaru-session
      ${pkgs.python3}/bin/python - <<'PY'
      import configparser
      import math
      import tomllib
      from pathlib import Path
      from subprocess import run

      desktop = configparser.ConfigParser(interpolation=None)
      desktop.optionxform = str
      desktop.read("${session}/${entry}")
      app = desktop["Desktop Entry"]
      assert app["Type"] == "Application" and app["Name"] == "Yambaru"
      assert app["DesktopNames"] == "Yambaru;"
      assert app["Exec"] == app["TryExec"] == "${session}/bin/yambaru-session"
      assert not app.getboolean("Hidden", False) and not app.getboolean("NoDisplay", False)
      assert tomllib.loads(Path("${file { }}").read_text()) == {"version": 1}
      explicit = tomllib.loads(Path("${file { keyboard.bindings = [ ]; }}").read_text())
      assert explicit["keyboard"] == {"bindings": []}
      empty_modes = tomllib.loads(Path("${file { keyboard.modes = { }; }}").read_text())
      assert empty_modes["keyboard"] == {"modes": {}}
      reset_zoom = {"code": 62, "modifiers": ["super"], "action": "reset-zoom"}
      zoom = [
          {"symbol": "F2", "modifiers": ["super"], "action": "zoom-in"},
          {"code": 61, "modifiers": ["super"], "action": "zoom-out"},
          reset_zoom,
      ]
      modes = tomllib.loads(Path("${modeProfile}").read_text())
      assert modes["keyboard"] == {
          "extra_bindings": [
              {"code": 32, "modifiers": ["super"], "action": "enter-mode", "name": "Arrange"},
              reset_zoom,
          ],
          "modes": {
              "Arrange": [
                  {"code": 34, "action": "toggle-grid", "label": "Grid layout"},
                  {"symbol": "d", "action": "toggle-deck"},
                  {"symbol": "s", "action": "toggle-scratch-workspace", "label": "Temporary workspace"},
                  {"symbol": "m", "action": "enter-mode", "name": "More"},
              ],
              "More": [{"symbol": "f", "action": "toggle-floating"}, *zoom],
          },
      }
      moves = tomllib.loads(Path("${moveProfile}").read_text())
      assert moves["keyboard"] == {"extra_bindings": [
          {"code": 104, "modifiers": ["super", "ctrl"], "action": "move-to-previous-workspace", "cooldown_ms": 150},
          {"code": 109, "modifiers": ["super", "ctrl"], "action": "move-to-next-workspace", "cooldown_ms": 150, "trigger": "press"},
      ]}
      labeled = tomllib.loads(Path("${labeled}").read_text())
      assert labeled["keyboard"] == {
          "bindings": [{"code": 59, "modifiers": ["super"], "action": "shortcut-help", "label": "Aide clavier"}],
          "extra_bindings": [{"symbol": "Return", "action": "spawn", "command": ["foot"],
                              "trigger": "release", "label": "é" * 48}],
      }
      remapped = tomllib.loads(Path("${remapped}").read_text())
      assert remapped["keyboard"] == {"bindings": [
          {"code": 33, "modifiers": ["super"], "action": "toggle-maximized", "cooldown_ms": 150},
          {"symbol": "comma", "modifiers": ["super"], "action": "toggle-fullscreen", "trigger": "press"},
          {"symbol": "f", "modifiers": ["super", "ctrl"], "action": "toggle-simulated-fullscreen", "cooldown_ms": 175},
          {"symbol": "space", "modifiers": ["super", "ctrl"], "action": "toggle-floating", "cooldown_ms": 250},
          {"symbol": "t", "modifiers": ["super", "ctrl"], "action": "toggle-always-on-top", "cooldown_ms": 225},
          {"code": 20, "modifiers": ["super", "ctrl", "shift"], "action": "toggle-sticky", "cooldown_ms": 200},
          {"code": 47, "modifiers": ["super", "ctrl"], "action": "toggle-vertical", "cooldown_ms": 100},
          {"code": 34, "modifiers": ["super", "ctrl"], "action": "toggle-grid", "cooldown_ms": 100},
          {"code": 50, "modifiers": ["super", "ctrl"], "action": "toggle-monocle", "cooldown_ms": 125},
          {"code": 32, "modifiers": ["super", "ctrl"], "action": "toggle-deck", "cooldown_ms": 150},
          {"code": 48, "modifiers": ["alt"], "action": "toggle-split", "cooldown_ms": 150},
          {"symbol": "b", "modifiers": ["alt", "shift"], "action": "rotate-split"},
          {"code": 48, "modifiers": ["alt", "ctrl"], "action": "cycle-split"},
          {"code": 60, "action": "increase-master-count", "cooldown_ms": 150},
          {"code": 61, "action": "decrease-master-count"},
          {"code": 62, "action": "cycle-master-width"},
          {"code": 26, "modifiers": ["super", "ctrl"], "action": "stack-left", "cooldown_ms": 150},
          {"symbol": "bracketright", "modifiers": ["super", "ctrl"], "action": "unstack", "trigger": "press"},
          {"symbol": "Tab", "modifiers": ["super", "ctrl"], "action": "toggle-tabs", "cooldown_ms": 150},
          {"code": 19, "modifiers": ["alt"], "action": "cycle-width", "cooldown_ms": 150},
          {"symbol": "w", "modifiers": ["alt"], "action": "toggle-fit", "trigger": "press"},
          {"symbol": "r", "modifiers": ["alt", "shift"], "action": "cycle-height"},
          {"code": 19, "modifiers": ["alt", "ctrl"], "action": "reset-height"},
          {"code": 49, "modifiers": ["super", "ctrl"], "action": "minimize", "cooldown_ms": 150},
          {"code": 49, "modifiers": ["super", "ctrl", "shift"], "action": "restore-minimized", "trigger": "press", "cooldown_ms": 200},
          {"code": 13, "modifiers": ["super", "shift"], "action": "stash", "cooldown_ms": 200},
          {"symbol": "equal", "modifiers": ["super"], "action": "toggle-scratchpad", "trigger": "press"},
          {"code": 13, "modifiers": ["super", "ctrl"], "action": "cycle-scratchpad", "cooldown_ms": 100},
          {"code": 23, "modifiers": ["super", "shift"], "action": "toggle-presentation"},
          {"code": 99, "modifiers": ["shift"], "action": "screenshot"},
          {"code": 99, "action": "screenshot-output"},
          {"code": 99, "modifiers": ["ctrl"], "action": "screenshot-window"},
          *zoom,
          {"code": 36, "modifiers": ["alt"], "action": "switch-window"},
          {"code": 36, "modifiers": ["alt", "ctrl"], "action": "switch-window-workspace"},
          {"code": 36, "modifiers": ["alt", "super"], "action": "switch-window-output"},
          {"symbol": "j", "modifiers": ["alt", "shift"], "action": "switch-window-app"},
      ]}
      cleared_moves = tomllib.loads(Path("${clearMoves}").read_text())
      assert cleared_moves["include"] == ["moves.toml"]
      assert cleared_moves["keyboard"] == {"extra_bindings": []}
      base = tomllib.loads(Path("${base}").read_text())
      assert base["keyboard"]["bindings"][0]["action"] == "quit"
      assert base["keyboard"]["repeat_rate_hz"] == 31
      assert base["scene"]["window"]["rules"] == [{"app_id": "from-settings", "radius": 200}]
      profile = tomllib.loads(Path("${profile}").read_text())
      assert profile["include"] == ["base.toml"]
      assert base["desktop"]["drm_lease"] is True
      assert "drm_lease" not in profile["desktop"]
      assert base["desktop"]["ipc_reload"] is True
      assert base["desktop"]["render_node"] == "/dev/dri/renderD191"
      assert "render_node" not in profile["desktop"]
      assert "ipc_reload" not in profile["desktop"]
      no_reload = tomllib.loads(Path("${disableReload}").read_text())
      assert no_reload["include"] == ["base.toml"] and no_reload["desktop"]["ipc_reload"] is False
      assert "ipc_pick" not in profile["desktop"]
      assert no_reload["desktop"]["ipc_pick"] is False
      assert "ipc_pick_color" not in profile["desktop"]
      assert no_reload["desktop"]["ipc_pick_color"] is False
      assert "shell" not in profile["desktop"]
      assert "clipboard_manager" not in profile["desktop"]
      assert "xwayland" not in profile["desktop"]
      assert "screen_reader" not in profile["desktop"]
      assert "screencast" not in profile["desktop"]
      assert "global_shortcuts" not in profile["desktop"]
      grants = tomllib.loads(Path("${globalProfile}").read_text())
      assert grants["desktop"] == {"global_shortcuts": True}
      assert grants["keyboard"] == {
          "bindings": [{"code": 31, "action": "stop-global-shortcuts"}],
          "extra_bindings": [{"code": 32, "modifiers": ["super"], "action": "global-shortcut",
                              "app_id": "org.example.App", "name": "talk"}],
      }
      assert "rules" not in profile["desktop"]
      placement = tomllib.loads(Path("${placement}").read_text())
      assert "overview_corners" not in profile["desktop"]
      assert "workspace_groups" not in profile["desktop"]
      corners = {
          "eDP-1": ["top-left", "bottom-right"],
          "Virtual.2": ["top-left", "top-right", "bottom-left", "bottom-right"],
      }
      system_profile = tomllib.loads(Path("${
        systemInstall.xdg.configFile."yambaru/config.toml".source
      }").read_text())
      assert system_profile["desktop"]["overview_corners"] == corners
      assert placement["desktop"]["overview_corners"] == corners
      groups = {"eDP-1": "Desk A", "Virtual.2": "Desk A", "DP-1": "desk A",
                "outPath": "Desk A", 'DP-"test': "desk\\left"}
      assert system_profile["desktop"]["workspace_groups"] == groups
      assert placement["desktop"]["workspace_groups"] == groups
      assert placement["desktop"]["rules"] == [
          {"app_id": "org.example.Terminal", "output": "DP-1", "workspace": "new", "floating": True},
          {"app_id": "org.example.terminal", "floating": True},
      ]
      assert placement["scene"]["window"] == {"radius": 9, "rules": [
          {"app_id": "org.example.Terminal", "radius": 0, "ring": 255, "shadow": 12,
           "opacity": 1, "inactive_dim": 32, "preview_dim": 48, "backdrop_dim": 64, "shadow_alpha": 80},
          {"app_id": "org.example.terminal", "opacity": 255},
      ]}
      cleared = tomllib.loads(Path("${clearPlacement}").read_text())
      assert cleared["include"] == ["placement.toml"] and cleared["desktop"]["rules"] == []
      assert cleared["desktop"]["overview_corners"] == {}
      assert cleared["desktop"]["workspace_groups"] == {}
      assert cleared["scene"]["window"] == {"rules": []}
      sharing = tomllib.loads(Path("${castProfile}").read_text())
      assert sharing["desktop"]["screencast"] is True
      assert sharing["keyboard"]["bindings"] == [
          {"code": 31, "modifiers": ["super", "shift"], "action": "stop-sharing"},
          {"code": 31, "modifiers": ["super", "ctrl", "shift"], "action": "switch-sharing"},
      ]
      extra_stop = tomllib.loads(Path("${extraStop}").read_text())
      assert extra_stop["desktop"]["screencast"] is True
      assert extra_stop["keyboard"] == {"bindings": [], "extra_bindings": sharing["keyboard"]["bindings"]}
      disabled = tomllib.loads(Path("${disableCast}").read_text())
      assert disabled["include"] == ["sharing.toml"] and disabled["desktop"]["screencast"] is False
      assert tomllib.loads(Path("${x11Profile}").read_text())["desktop"]["xwayland"] is True
      reader = tomllib.loads(Path("${readerProfile}").read_text())["desktop"]
      assert reader["screen_reader"] is True and reader["ipc_pick"] is True
      assert reader["ipc_pick_color"] is True
      panels = tomllib.loads(Path("${shellProfile}").read_text())["desktop"]
      assert panels["shell"] == [["waybar", "-c", f"panel {i}", ""] for i in range(8)]
      assert panels["autostart"] == [["foot"]] * 32
      assert panels["clipboard_manager"] == ["/opt/bin/manager", "a label", ""]
      clear = tomllib.loads(Path("${clearShell}").read_text())
      assert clear["include"] == ["panels.toml"] and clear["desktop"]["shell"] == []
      assert clear["desktop"]["clipboard_manager"] == []
      assert profile["outputs"]["Virtual-1"]["mode"] == "sdr"
      assert profile["outputs"]["Virtual-1"]["scale"] == 1.5
      assert profile["outputs"]["Virtual-1"]["timing"] == {"width": 1280, "height": 720, "refresh_mhz": 60001}
      assert profile["outputs"]["DP-1"] == {"mode": "auto"}
      calibrated = tomllib.loads(Path("${
        file { outputs.DP-1.icc_profile = "/opt/Écran/$HOME/../display profile.icc "; }
      }").read_text())
      assert calibrated["outputs"]["DP-1"] == {"icc_profile": "/opt/Écran/$HOME/../display profile.icc "}
      print("session: ICC paths preserved literally")
      assert profile["outputs"]["DP-2"]["mode"] == "hdr"
      assert profile["outputs"]["DP-2"]["white_nits"] == 180
      assert profile["outputs"]["DP-2"]["temperature_kelvin"] == 4100
      assert profile["outputs"]["DP-2"]["vrr"] == "fullscreen"
      assert profile["outputs"]["DP-2"]["direct_scanout"] is True
      assert abs(profile["outputs"]["DP-2"]["scale"] - 121 / 120) <= math.ulp(121 / 120)
      assert profile["outputs"]["DP-2"]["rotation"] == 270
      assert profile["keyboard"] == {"repeat_delay_ms": 325}
      assert profile["scene"]["window"] == {"radius": 8}
      lock = tomllib.loads(Path("${lockProfile}").read_text())
      assert lock["desktop"]["idle_lock_seconds"] == 86400
      assert lock["desktop"]["lock_display_off_seconds"] == 30
      assert lock["keyboard"]["bindings"] == [
          {"code": 38, "modifiers": ["super"], "action": "lock", "trigger": "press", "cooldown_ms": 0}
      ]

      # Home Manager links both files; includes resolve beside the link, not in the store.
      config = Path.cwd() / "desktop" / "config.toml"
      config.parent.mkdir()
      config.symlink_to("${profile}")
      check = ["${yambaru}/bin/yambaru", "--check-config"]
      missing = run([*check, config], env={}, timeout=10)
      assert missing.returncode == 1, missing.returncode
      config.with_name("base.toml").symlink_to("${base}")
      run([*check, config], env={}, timeout=10, check=True)
      fixed = config.with_name("fixed.toml")
      fixed.symlink_to("${file { outputs.DP-1.direct_scanout = true; }}")
      tearing = config.with_name("tearing.toml")
      tearing.symlink_to("${
        file {
          include = [ "fixed.toml" ];
          outputs.DP-1.allow_tearing = true;
        }
      }")
      assert tomllib.loads(tearing.read_text())["outputs"]["DP-1"] == {"allow_tearing": True}
      run([*check, tearing], env={}, timeout=10, check=True)
      mirrors = config.with_name("mirrors.toml")
      mirrors.symlink_to("${mirrorProfile}")
      assert tomllib.loads(mirrors.read_text())["outputs"]["Projector"] == {
          "mirror_of": "Panel", "mirror_private_apps": ["org.example.Chat"],
          "vrr": "always", "rotation": 90, "scale": 1, "direct_scanout": False,
      }
      run([*check, mirrors], env={}, timeout=10, check=True)
      chain = config.with_name("chain.toml")
      chain.symlink_to("${
        file {
          include = [ "mirrors.toml" ];
          outputs.Panel.mirror_of = "Other";
        }
      }")
      conflict = run([*check, chain], env={}, timeout=10, capture_output=True)
      assert conflict.returncode == 1 and b"mirror_of" in conflict.stderr, conflict.stderr
      assert b"org.example.Chat" not in conflict.stderr
      assert tomllib.loads(Path("${touchProfile}").read_text())["touchscreens"] == {
          "USB Touch Panel": {"output": "Virtual-1"},
          "pci-0000:00:14.0-usb-0:2:1.0": {"output": "DP-2"},
      }
      assert tomllib.loads(Path("${touchProfile}").read_text())["tablets"] == {
          "USB Pen 1.0": {"output": "Virtual-1"},
          "pci-0000:00:14.0-usb-0:2:1.0": {"target": "active-output"},
          "Stylus": {"target": "focused-window"},
      }
      run([*check, "${touchProfile}"], env={}, timeout=10, check=True)
      run([*check, "${x11Profile}"], env={}, timeout=10, check=True)
      moves_path = config.with_name("moves.toml")
      moves_path.symlink_to("${moveProfile}")
      clear_path = config.with_name("clear-moves.toml")
      clear_path.symlink_to("${clearMoves}")
      for path in (moves_path, clear_path):
          run([*check, path], env={}, timeout=10, check=True)
      toggle_path = config.with_name("toggle.toml")
      toggle_path.symlink_to("${file { keyboard.extra_bindings = [ toggleScratchpad ]; }}")
      stash_path = config.with_name("stash.toml")
      stash_path.symlink_to("${file inheritedToggle}")
      for path in (toggle_path, stash_path):
          run([*check, path], env={}, timeout=10, check=True)
      notes_path = config.with_name("notes.toml")
      notes_path.symlink_to("${namedProfile}")
      assert tomllib.loads(notes_path.read_text())["keyboard"]["extra_bindings"] == [
          {"code": 49, "modifiers": ["super"], "action": "scratchpad",
           "name": "Notes_1.x-y", "command": ["foot", "--app-id=notes"]},
          {"code": 20, "modifiers": ["super", "ctrl"], "action": "toggle-window-tag", "name": "Project.A"},
          {"code": 20, "modifiers": ["super", "ctrl", "shift"],
           "action": "toggle-workspace-subscription", "name": "Project.A"},
      ]
      run([*check, notes_path], env={}, timeout=10, check=True)
      run([*check, "${sizing}"], env={}, timeout=10, check=True)
      run([*check, "${labeled}"], env={}, timeout=10, check=True)
      run([*check, "${
        file { keyboard.bindings = [ scratchWorkspace ]; }
      }"], env={}, timeout=10, check=True)
      alias_path = config.with_name("alias.toml")
      alias_path.symlink_to("${inheritedNotes alias}")
      conflict_path = config.with_name("conflict.toml")
      conflict_path.symlink_to("${inheritedNotes conflict}")
      # Only the included base table can supply an exit after leaving More.
      config.with_name("zoom-out.toml").symlink_to("${file { keyboard.bindings = [ zoomOut ]; }}")
      inherited_zoom = config.with_name("inherited-zoom.toml")
      inherited_zoom.symlink_to("${file inheritedZoom}")
      mode_only = config.with_name("mode-only.toml")
      mode_only.symlink_to("${file (modeOnlyZoom // { include = [ "base.toml" ]; })}")
      # The offline checker deliberately reports the stage, not user input.
      for good, *conflicts in (
          (alias_path, conflict_path),
          (inherited_zoom, mode_only),
          ("${modeProfile}",
           "${
             modeWith [
               {
                 symbol = "m";
                 action = "enter-mode";
                 name = "more";
               }
             ]
           }",
           "${
             modeWith [
               modeGrid
               {
                 symbol = "g";
                 action = "focus-left";
               }
             ]
           }"),
          ("${modeMinimize [ restore ]}", "${modeMinimize [ ]}"),
          ("${
            modeWith [
              notes
              alias
            ]
          }", "${
            modeWith [
              notes
              conflict
            ]
          }"),
          ("${remapped}", "${file { keyboard.extra_bindings = pressActions; }}"),
          ("${
            file {
              keyboard.extra_bindings = [
                increaseMasterCount
                decreaseMasterCount
                cycleMasterWidth
              ];
            }
          }", "${
            file {
              keyboard.bindings = [ increaseMasterCount ];
              keyboard.extra_bindings = [
                {
                  symbol = "F2";
                  action = "cycle-master-width";
                }
              ];
            }
          }"),
          ("${file { keyboard.bindings = superG; }}", "${file { keyboard.extra_bindings = superG; }}"),
          ("${file { keyboard.extra_bindings = [ simulated ]; }}", "${
            file { keyboard.extra_bindings = [ shiftedF ]; }
          }"),
          ("${helpKey superCtrl}", "${helpKey [ "super" ]}"),
          ("${topSymbol alwaysOnTop.modifiers}", "${topSymbol [ "super" ]}"),
          ("${topCode alwaysOnTop.modifiers}", "${topCode [ "super" ]}"),
          ("${stickySymbol sticky.modifiers}", "${stickySymbol superShift}"),
          ("${stickyCode sticky.modifiers}", "${stickyCode superShift}"),
          ("${leftCode superCtrl}", "${leftCode [ "super" ]}"),
          ("${leftSymbol superCtrl}", "${leftSymbol [ "super" ]}"),
          ("${rightCode superCtrl}", "${rightCode [ "super" ]}"),
          ("${rightSymbol superCtrl}", "${rightSymbol [ "super" ]}"),
          ("${verticalCode superCtrl}", "${verticalCode [ "super" ]}"),
          ("${verticalSymbol superCtrl}", "${verticalSymbol [ "super" ]}"),
          ("${bCode [ "alt" ]}", "${bCode [ "super" ]}", "${bCode superShift}", "${bCode superCtrl}"),
          ("${bSymbol [ "alt" ]}", "${bSymbol [ "super" ]}", "${bSymbol superShift}", "${bSymbol superCtrl}"),
          ("${tabCode superCtrl}", "${tabCode [ "super" ]}"),
          ("${tabSymbol superCtrl}", "${tabSymbol [ "super" ]}"),
          ("${recentTab spareAlt}", "${recentTab [ "alt" ]}", "${
            recentTab [
              "alt"
              "shift"
            ]
          }",
           "${
             recentTab [
               "alt"
               "ctrl"
             ]
           }", "${
             recentTab [
               "alt"
               "super"
             ]
           }"),
          ("${recentGrave spareAlt}", "${recentGrave [ "alt" ]}", "${
            recentGrave [
              "alt"
              "shift"
            ]
          }"),
          ("${rCode [ "alt" ]}", "${rCode [ "super" ]}", "${rCode superShift}", "${rCode superCtrl}"),
          ("${rSymbol [ "alt" ]}", "${rSymbol [ "super" ]}", "${rSymbol superShift}", "${rSymbol superCtrl}"),
          ("${wCode [ "alt" ]}", "${wCode [ "super" ]}"),
          ("${wSymbol [ "alt" ]}", "${wSymbol [ "super" ]}"),
          ("${minusCode [ "alt" ]}", "${minusCode [ "super" ]}", "${minusCode superShift}", "${minusCode superCtrl}"),
          ("${minusSymbol [ "alt" ]}", "${minusSymbol [ "super" ]}", "${minusSymbol superShift}", "${minusSymbol superCtrl}"),
          ("${commaKey fullscreen "gb"}", "${commaKey fullscreen "fr"}"),
          ("${commaKey shiftedComma "gb"}", "${commaKey shiftedComma "fr"}"),
          ("${spaceKey "ctrl"}", "${spaceKey "shift"}"),
          ("${pageKey "ctrl"}", "${pageKey "shift"}"),
          ("${layoutKeys "gb"}", "${layoutKeys "de"}"),
      ):
          run([*check, good], env={}, timeout=10, check=True)
          for bad in conflicts:
              conflict = run([*check, bad], env={}, timeout=10, capture_output=True)
              assert conflict.returncode == 1, (bad, conflict.returncode)
              assert b"check keyboard settings" in conflict.stderr, conflict.stderr
      print("Desktop shortcut additions and XKB conflicts checked")
      opted_out = config.with_name("no-reload.toml")
      opted_out.symlink_to("${disableReload}")
      run([*check, opted_out], env={}, timeout=10, check=True)

      terminal = tomllib.loads(Path("${terminalProfile}").read_text())["keyboard"]
      replace = {"code": 21, "action": "replace-terminal", "app_id": "org.example.Terminal",
                 "command": ["editor", "", "literal; $HOME"]}
      assert terminal["bindings"][1] == {**replace, "cooldown_ms": 100}
      assert terminal["modes"]["Arrange"] == [replace]
      run([*check, "${terminalProfile}"], env={}, timeout=10, check=True)

      # A window grant needs neither of the portal services.
      assist = tomllib.loads(Path("${assistProfile}").read_text())
      assert assist["desktop"] == {"screencast": False, "global_shortcuts": False}
      assert assist["keyboard"]["extra_bindings"] == [
          {"code": 21, "modifiers": ["super"], "action": "assist-window",
           "app_id": "org.yambaru.AssistTest", "command": ["/etc/session-test/assist-probe"]}
      ]
      run([*check, "${assistProfile}"], env={}, timeout=10, check=True)

      # The stock package lacks portal support. Check the effective value after includes.
      unsupported = run([*check, "${globalProfile}"], env={}, timeout=10, capture_output=True)
      assert unsupported.returncode == 1, unsupported.returncode
      assert b"desktop.global_shortcuts" in unsupported.stderr and b"portal" in unsupported.stderr
      conflict = run([*check, "${globalConflict}"], env={}, timeout=10, capture_output=True)
      assert conflict.returncode == 1 and b"check keyboard settings" in conflict.stderr
      enabled = config.with_name("sharing.toml")
      enabled.symlink_to("${castProfile}")
      config.with_name("extra-stop.toml").symlink_to("${extraStop}")
      inherited = config.with_name("inherited-stop.toml")
      inherited.symlink_to("${file inheritedStop}")
      assert tomllib.loads(inherited.read_text())["keyboard"] == {"bindings": []}
      for path in (enabled, inherited):
          # Only the missing portal may prevent startup, not a missing stop key.
          unsupported = run([*check, path], env={}, timeout=10, capture_output=True)
          assert unsupported.returncode == 1, unsupported.returncode
          assert b"desktop.screencast" in unsupported.stderr and b"portal" in unsupported.stderr, unsupported.stderr
      disabled = config.with_name("disabled.toml")
      disabled.symlink_to("${disableCast}")
      run([*check, disabled], env={}, timeout=10, check=True)

      rules = config.with_name("placement.toml")
      rules.symlink_to("${placement}")
      override = config.with_name("clear.toml")
      override.symlink_to("${clearPlacement}")
      for path in (rules, override):
          run([*check, path], env={}, timeout=10, check=True)
      PY
      touch "$out"
    '';

  yambaru-session-vm =
    sessionVm
      {
        sessionName = "yambaru-session-vm";
        sessionTest = ./login.py;
      }
      {
        environment.etc = {
          "session-test/config.toml".source = profile;
          "session-test/base.toml".source = base;
        };
      };

  yambaru-assist-vm =
    sessionVm
      {
        sessionName = "yambaru-assist-vm";
        sessionTest = ./assist.py;
        sessionLog = false;
      }
      {
        boot.kernelParams = [ "yambaru.assist-test=1" ];
        # The controller starts the case-only decoy as the logged-in user,
        # outside the compositor's private launcher PATH.
        environment.systemPackages = [ pkgs.foot ];
        environment.etc = {
          "session-test/assist-guest".source = ./assist.py;
          "session-test/assist-probe".source = assistProbe;
          "session-test/assist.toml".source = assistProfile;
        };
        virtualisation = offline;
      };

  yambaru-shortcuts-vm = shortcutsVm "yambaru-shortcuts-vm" [ ];
  yambaru-portal-services-vm = shortcutsVm "yambaru-portal-services-vm" [
    "yambaru.combined-portals=1"
  ];

  yambaru-browser-cast-vm =
    sessionVm
      {
        sessionName = "yambaru-browser-cast-vm";
        signalPolicy = "sdr";
        sessionTest = ./cast_browser.py;
        sessionLog = false;
      }
      {
        imports = [ castServices ];
        boot.kernelParams = [ "yambaru.cast-browser=1" ];
        environment.systemPackages = [ pkgs.firefox ];
        environment.etc = {
          "session-test/cast-browser-guest".source = ./cast_browser.py;
          "session-test/share.html".source = ./share.html;
        };
        virtualisation = offline // {
          memorySize = 3072;
        };
      };

  yambaru-apps-vm =
    sessionVm
      {
        sessionName = "yambaru-apps-vm";
        sessionTest = ./apps.py;
      }
      {
        environment.systemPackages = [ pkgs.firefox ];
        environment.etc."session-test/selection.html".source = ./selection.html;
        virtualisation = offline // {
          memorySize = 3072;
        };
      };

  yambaru-lock-vm =
    sessionVm
      {
        sessionName = "yambaru-lock-vm";
        signalPolicy = "auto";
        sessionTest = ./lock.py;
        lock = true;
      }
      (
        { config, ... }:
        let
          pam = "${config.security.pam.package}/lib/security";
          auth = config.security.pam.services.swaylock.rules.auth;
          policy = "/run/yambaru-deny";
          hold = pkgs.writeScript "hold-second-request" ''
            #!${pkgs.python3}/bin/python3 -I
            import os
            from pathlib import Path
            from select import select

            if Path("${policy}").stat().st_size == 0:
                # The controller owns the fresh release pipe for this lock.
                fd = os.open("/run/yambaru-release", os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
                Path("/run/user/1000/entered").mkdir()
                if not select([fd], [], [], 5)[0] or os.read(fd, 1) != b"1":
                    raise SystemExit(1)
          '';
        in
        {
          imports = [ announcementBus ];
          boot.kernelParams = [ "yambaru.lock-test=1" ];
          environment.etc."session-test/lock-guest".source = ./lock.py;
          virtualisation = offline;

          # This guest alone denies the first request by policy. The observer
          # holds the second before the unchanged normal authentication stack.
          security.pam.services.swaylock.rules.auth = {
            test-policy = {
              order = auth.unix.order - 2;
              control = "required";
              modulePath = "${pam}/pam_listfile.so";
              args = [
                "quiet"
                "item=user"
                "sense=deny"
                "onerr=fail"
                "file=${policy}"
              ];
            };
            test-hold = {
              order = auth.unix.order - 1;
              control = "requisite";
              modulePath = "${pam}/pam_exec.so";
              args = [
                "quiet"
                "quiet_log"
                "${hold}"
              ];
            };
            # Successful UNIX authentication skips the terminal deny rule.
            test-denied = {
              order = auth.deny.order + 1;
              control = "optional";
              modulePath = "${pam}/pam_exec.so";
              args = [
                "quiet"
                "quiet_log"
                "${pkgs.coreutils}/bin/mkdir"
                "/run/user/1000/denied"
              ];
            };
          };
        }
      );

  yambaru-shell-vm =
    sessionVm
      {
        sessionName = "yambaru-shell-vm";
        sessionTest = ./shell.py;
      }
      {
        # The normal login's user bus is shared by mako and notify-send.
        services.dbus.enable = true;
        environment.systemPackages = [
          pkgs.waybar
          pkgs.mako
          pkgs.libnotify
        ];
        virtualisation = offline;
      };

  yambaru-accessibility-vm =
    sessionVm
      {
        sessionName = "yambaru-accessibility-vm";
        sessionTest = ./accessibility.py;
        sessionLog = false;
      }
      {
        imports = [ announcementBus ];
        boot.kernelParams = [ "yambaru.accessibility-test=1" ];
        environment.etc."session-test/accessibility-guest".source = ./accessibility.py;
        virtualisation = offline;
      };

  yambaru-x11-vm =
    sessionVm
      {
        sessionName = "yambaru-x11-vm";
        sessionTest = ./x11.py;
        sessionLog = false;
      }
      {
        boot.kernelParams = [ "yambaru.x11-test=1" ];
        environment.etc."session-test/x11-guest".source = ./x11.py;
        # Use the standard socket directory from systemd's x11.conf, not an X server.
        environment.systemPackages = [ pkgs.tk ];
        virtualisation = offline;
      };

  yambaru-x11-mixed-vm =
    sessionVm
      {
        sessionName = "yambaru-x11-mixed-vm";
        sessionTest = ./x11_mixed.py;
        sessionLog = false;
      }
      {
        boot.kernelParams = [ "yambaru.x11-mixed-test=1" ];
        environment.etc."session-test/x11-mixed-guest".source = ./x11_mixed.py;
        environment.etc."session-test/x11-scale.tcl".source = ./x11_scale.tcl;
        environment.systemPackages = [ pkgs.tk ];
        virtualisation = offline;
      };

  yambaru-x11-drag-vm = dragVm "yambaru-x11-drag-vm" [ ];
  yambaru-x11-to-wayland-vm = dragVm "yambaru-x11-to-wayland-vm" [ "yambaru.x11-source=1" ];

  yambaru-cast-vm = castVm "yambaru-cast-vm" [ ];
  yambaru-output-cast-vm = castVm "yambaru-output-cast-vm" [ "yambaru.switch-outputs=1" ];
  yambaru-window-cast-vm = castVm "yambaru-window-cast-vm" [ "yambaru.windows=1" ];

  yambaru-sleep-vm =
    sessionVm
      {
        sessionName = "yambaru-sleep-vm";
        sessionTest = ./sleep.py;
        sessionLog = false;
      }
      {
        boot.kernelParams = [ "yambaru.sleep-test=1" ];
        security.polkit.enable = true;
        environment.etc = {
          "session-test/sleep-guest".source = ./sleep.py;
          "session-test/yam".source = "${yambaru}/bin/yam";
          "session-test/swayidle".source = "${pkgs.swayidle}/bin/swayidle";
        };
        virtualisation = offline;
      };
}
