{
  pkgs,
  libinput,
  yambaru,
  native ? false,
  clients ? null,
  compare ? native,
}:
let
  checkInput = pkgs.writers.writePython3Bin "check-input" {
    libraries = [ pkgs.python3Packages.evdev ];
  } ./devices.py;
  python = pkgs.python3.withPackages (p: [ p.evdev ]);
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
    export PATH=${pkgs.lib.makeBinPath [
      (observer "stock" pkgs.libinput)
      (observer "patched" libinput)
    ]}:$PATH
    exec ${python}/bin/python -u ${./.}/pad.py
  '';
  nativeInput = pkgs.writeShellScriptBin "check-native" ''
    exec ${python}/bin/python -u ${./.}/native.py
  '';
  login = {
    users.users.pilot = {
      isNormalUser = true;
      uid = 1000;
    };
    services.getty.autologinUser = "pilot";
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
        printf 'version = 1\n[outputs."%s"]\nmode = "hdr"\nwhite_nits = 203\n' "$connector" \
          > "$XDG_RUNTIME_DIR/output.toml"
        cp "$XDG_RUNTIME_DIR/output.toml" "$XDG_RUNTIME_DIR/pads.toml"
        exec ${yambaru}/bin/yambaru --native --drm-driver vkms --socket yambaru-0 \
          --config "$XDG_RUNTIME_DIR/pads.toml" --export-sdr "$connector"
      fi
    '';
  };
in
assert !native || (clients != null && compare);
pkgs.testers.runNixOSTest {
  name = "yambaru-vm";

  nodes.machine = {
    imports = pkgs.lib.optional compare login;
    boot.kernelModules = [ "vkms" ];
    hardware.uinput.enable = true;

    environment.systemPackages = [
      yambaru
      libinput.bin
      checkInput
    ] ++ pkgs.lib.optional compare compareInput ++ pkgs.lib.optionals native [
      clients
      nativeInput
      pkgs.kbd
    ];

    # Leave device classification to udev's input_id builtin.
    services.udev.extraRules = ''
      SUBSYSTEM=="input", KERNEL=="event*", ATTRS{name}=="Yambaru Touchpad", ENV{ID_INTEGRATION}="internal"
      SUBSYSTEM=="input", KERNEL=="event*", ATTRS{name}=="Yambaru External Touchpad", ENV{ID_INTEGRATION}="external"
    '';
  };

  testScript = ''
    from datetime import timedelta

    machine.wait_for_unit("multi-user.target")
    print(machine.succeed("check-input", timeout=timedelta(seconds=30)))
  '' + pkgs.lib.optionalString compare ''
    machine.wait_for_file("/run/user/1000/tty-session", timeout=timedelta(seconds=30))
    machine.succeed(
        'test "$(loginctl show-seat seat0 -p ActiveSession --value)" = '
        '"$(cat /run/user/1000/tty-session)"'
    )
    print(machine.succeed("compare-input", timeout=timedelta(seconds=30)))
    machine.succeed("udevadm settle --timeout=10")
  '' + pkgs.lib.optionalString native ''
    try:
        print(machine.succeed("check-native", timeout=timedelta(seconds=90)))
    finally:
        print(machine.execute("cat /run/user/1000/yambaru.log")[1])
  '';
}
