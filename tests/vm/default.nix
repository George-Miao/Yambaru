{
  pkgs,
  libinput,
  yambaru,
  desktop ? false,
  signalPolicy ? "hdr",
  sessionModule ? null,
  sessionTest ? null,
  sessionName ? "yambaru-session-vm",
  lock ? false,
  sessionLog ? true,
  native ? desktop,
  navigation ? false,
  devices ? false,
  clients ? null,
  compare ? native && !navigation && !devices && !desktop,
}:
let
  workspaces = navigation || devices || desktop;
  installed = sessionTest != null;
  twoHeads =
    installed
    && builtins.elem sessionName [
      "yambaru-x11-mixed-vm"
      "yambaru-output-cast-vm"
    ];
  dual = import ../../nix/dual-vkms.nix { inherit pkgs; };
  # The general capability probe requires a default single-head card. In
  # two-head guests create two routes on one card before unlocking the tty.
  prepare = if twoHeads then dual.topology else "check-input";
  # Never export a PAM test log, even if a caller requests session diagnostics.
  publishLog = sessionLog && !lock;
  test =
    if desktop then
      "desktop"
    else if devices then
      "peripherals"
    else if navigation then
      "navigation"
    else
      "native";
  checkInput = pkgs.writers.writePython3Bin "check-input" {
    libraries = [ pkgs.python3Packages.evdev ];
  } ./devices.py;
  python = pkgs.python3.withPackages (p: [ p.evdev ] ++ pkgs.lib.optional desktop p.pillow);
  observer =
    name: input:
    pkgs.runCommand name
      {
        nativeBuildInputs = [
          pkgs.stdenv.cc
          pkgs.pkg-config
        ];
        buildInputs = [ input ];
      }
      ''
        mkdir -p $out/bin
        $CC -Wall -Werror ${./observe.c} -o $out/bin/${name} $(pkg-config --cflags --libs libinput)
      '';
  compareInput = pkgs.writeShellScriptBin "compare-input" ''
    export PATH=${
      pkgs.lib.makeBinPath [
        (observer "stock" pkgs.libinput)
        (observer "patched" libinput)
      ]
    }:$PATH
    exec ${python}/bin/python -u ${./.}/pad.py
  '';
  controller =
    if installed then
      "PYTHONPATH=${./.}:${../session} exec ${python}/bin/python -u ${sessionTest}"
    else
      "exec ${python}/bin/python -u ${./.}/${test}.py";
  nativeInput = pkgs.writeShellScriptBin "check-native" (
    pkgs.lib.optionalString lock ''
      export PATH=${pkgs.shadow}/bin:$PATH
    ''
    + controller
  );
  launcher =
    if desktop then
      "${python}/bin/python -u ${./.}/desktop.py --login "
    else
      pkgs.lib.optionalString devices "${python}/bin/python -u ${./.}/launch.py ";
  launch =
    if installed then
      ''${controller} --login "$connector"''
    else
      ''
        cp "$XDG_RUNTIME_DIR/output.toml" "$XDG_RUNTIME_DIR/pads.toml"
        ${pkgs.lib.optionalString (navigation || devices) "export YAMBARU_WORKSPACES_VKMS=1"}
        exec ${launcher}${yambaru}/bin/yambaru --native --drm-driver vkms --socket yambaru-0 \
          --config "$XDG_RUNTIME_DIR/pads.toml" ${
            pkgs.lib.optionalString (!workspaces) ''--export-sdr "$connector"''
          }
      '';
  login = {
    users.users.pilot = {
      isNormalUser = true;
      uid = 1000;
    };
    services.getty.autologinUser = "pilot";
    # Exercise libseat's unprivileged SwitchTo under stock logind policy.
    security.polkit.enable = pkgs.lib.mkIf (compare || lock) true;
    i18n.defaultLocale = "en_US.UTF-8";
    virtualisation.cores = 2;
    systemd.tmpfiles.rules = [ "p /run/start-yambaru 0644 root root -" ];
    # Use a real PAM/logind login, not su or a system service with a
    # fabricated XDG_SESSION_ID. Let the capability probe release DRM first.
    programs.bash.loginShellInit = ''
      if [ "$(tty)" = /dev/tty1 ] && [ "$USER" = pilot ]; then
        set -eu
        test ! -w /dev/uinput
        test "$XDG_RUNTIME_DIR" = /run/user/1000
        echo "$XDG_SESSION_ID" > "$XDG_RUNTIME_DIR/tty-session"
        read -r connector < /run/start-yambaru
        exec > "$XDG_RUNTIME_DIR/yambaru.log" 2>&1
        echo $$ > "$XDG_RUNTIME_DIR/yambaru.pid"
        export LIBSEAT_BACKEND=logind WAYLAND_DISPLAY=yambaru-0
        printf 'version = 1\n[outputs."%s"]\nmode = "${signalPolicy}"\nwhite_nits = 203\n' "$connector" \
          > "$XDG_RUNTIME_DIR/output.toml"
        ${launch}
      fi
    '';
  };
in
assert installed == (sessionModule != null);
assert !installed || desktop;
assert !lock || (native && installed);
assert !desktop || (!navigation && !devices && !compare);
assert !devices || (!navigation && !compare);
assert !workspaces || native;
assert !native || (clients != null && (compare || workspaces));
pkgs.testers.runNixOSTest {
  name =
    if installed then
      sessionName
    else if desktop then
      "yambaru-desktop-vm"
    else if devices then
      "yambaru-devices-vm"
    else if navigation then
      "yambaru-navigation-vm"
    else
      "yambaru-vm";

  nodes.machine = {
    imports =
      pkgs.lib.optional (compare || workspaces) login
      ++ pkgs.lib.optional installed sessionModule
      ++ pkgs.lib.optional twoHeads dual.module;
    # Keep the disposable seat awake while libinput handles the real lid switch.
    services.logind.settings.Login = pkgs.lib.optionalAttrs devices {
      HandleLidSwitch = "ignore";
    };
    boot.kernelModules = pkgs.lib.optional (!twoHeads) "vkms";
    hardware.uinput.enable = true;
    # Only the installed compositor package supplies the desktop's terminal.
    fonts = pkgs.lib.optionalAttrs desktop {
      fontconfig.enable = true;
      packages = [ pkgs.dejavu_fonts ];
    };

    # The installed session must get the daemon and CLI from the module.
    environment.systemPackages =
      pkgs.lib.optional (!installed) yambaru
      ++ [
        libinput.bin
        checkInput
      ]
      ++ pkgs.lib.optional compare compareInput
      ++ pkgs.lib.optional desktop pkgs.wayland-utils
      ++ pkgs.lib.optional (navigation || desktop) (observer "stock" pkgs.libinput)
      ++ pkgs.lib.optionals native [
        clients
        nativeInput
        pkgs.kbd
      ];

    # Leave device classification to udev's input_id builtin.
    services.udev.extraRules = ''
      SUBSYSTEM=="input", KERNEL=="event*", ATTRS{name}=="Yambaru Touchpad", ENV{ID_INTEGRATION}="internal"
      SUBSYSTEM=="input", KERNEL=="event*", ATTRS{name}=="Yambaru External Touchpad", ENV{ID_INTEGRATION}="external"
    ''
    + pkgs.lib.optionalString (installed && sessionName == "yambaru-session-vm") ''
      SUBSYSTEM=="input", KERNEL=="event*", ATTRS{name}=="Yambaru Login Touchscreen", ENV{ID_PATH}="pci-0000:00:14.0-usb-0:2:1.0", ENV{WL_OUTPUT}="DP-2"
    ''
    + pkgs.lib.optionalString devices ''
      SUBSYSTEM=="input", KERNEL=="event*", ATTRS{name}=="Yambaru Internal Keyboard", ENV{ID_INTEGRATION}="internal"
      SUBSYSTEM=="input", KERNEL=="event*", ATTRS{name}=="Yambaru USB Keyboard", ENV{ID_INTEGRATION}="external"
    '';
  };

  testScript = ''
    from datetime import timedelta

    machine.wait_for_unit("multi-user.target")
    print(machine.succeed("${prepare}", timeout=timedelta(seconds=30)))
  ''
  + pkgs.lib.optionalString (compare || workspaces) ''
    machine.wait_for_file("/run/user/1000/tty-session", timeout=timedelta(seconds=30))
    machine.succeed(
        'test "$(loginctl show-seat seat0 -p ActiveSession --value)" = '
        '"$(cat /run/user/1000/tty-session)"'
    )
  ''
  + pkgs.lib.optionalString compare ''
    print(machine.succeed("compare-input", timeout=timedelta(seconds=30)))
    machine.succeed("udevadm settle --timeout=10")
  ''
  +
    pkgs.lib.optionalString
      (
        installed
        && (
          lock
          || builtins.elem sessionName [
            "yambaru-sleep-vm"
            "yambaru-x11-vm"
          ]
        )
      )
      ''
        machine.succeed("mountpoint -q /sys/kernel/debug || mount -t debugfs debugfs /sys/kernel/debug")
      ''
  + pkgs.lib.optionalString (native && !publishLog) ''
    print(machine.succeed("check-native", timeout=timedelta(seconds=90)))
  ''
  + pkgs.lib.optionalString (native && publishLog) ''
    try:
        print(machine.succeed("check-native", timeout=timedelta(seconds=90)))
    finally:
        print(machine.execute("cat /run/user/1000/yambaru.log")[1])
  '';
}
