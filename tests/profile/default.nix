# Fresh guests by default. The foreground package needs a separate, explicitly selected login.
{
  rounds ? 3,
  tern ? null,
  foreground ? false,
}:
assert builtins.isInt rounds && rounds >= 1 && rounds <= (if foreground then 4 else 20);
let
  project = builtins.getFlake ("path:" + toString ../..);
  pkgs = import project.inputs.nixpkgs { system = "x86_64-linux"; };
  inherit (pkgs) lib;
  deps = import ../../nix/dependencies.nix { inherit pkgs; };
  inherit (import ../../nix/package.nix { inherit pkgs deps; }) fixture;
  terminal = if tern == null then "foot" else "tern";
  emulator =
    if tern == null then
      pkgs.foot
    else
      # The desktop wrapper adds an installer dialog helper. A new home
      # would then open one extra toplevel for each terminal, stealing focus.
      pkgs.runCommand "profile-tern" { nativeBuildInputs = [ pkgs.makeWrapper ]; } ''
        exe=${builtins.storePath tern}/libexec/tern/tern
        test -x "$exe"
        makeWrapper "$exe" "$out/bin/tern" --set PATH ${
          lib.makeBinPath [
            pkgs.bash
            pkgs.coreutils
          ]
        }
      '';
  python = pkgs.python3;
  programs = [
    fixture
    pkgs.niri
    pkgs.hyprland
    pkgs.firefox
    emulator
  ];
  guest = pkgs.writeShellScript "motion-guest" ''
    export PYTHONPATH=${../vm}
    export YAMBARU_PROFILE_DRM=${lib.getLib pkgs.libdrm}/lib/libdrm.so.2
    exec ${pkgs.python3.withPackages (p: [ p.evdev ])}/bin/python -Bu ${./.}/guest.py "$@"
  '';
  versions = builtins.toJSON {
    yambaru = builtins.baseNameOf fixture.outPath;
    niri = pkgs.niri.version;
    hyprland = pkgs.hyprland.version;
    firefox = pkgs.firefox.version;
    terminal = if tern == null then "foot ${pkgs.foot.version}" else builtins.baseNameOf tern;
    mesa = pkgs.mesa.version;
    qemu = pkgs.qemu.version;
    inherit rounds;
  };
  # Start the comparison machines and independent VKMS control serially.
  # They share CPU/memory limits and have no network interfaces.
  node = {
    boot.kernelModules = [
      "vkms"
      "virtio_gpu"
    ];
    hardware.graphics.enable = true;
    users.users.pilot = {
      isNormalUser = true;
      uid = 1000;
    };
    services.getty.autologinUser = "pilot";
    i18n.defaultLocale = "en_US.UTF-8";
    fonts.fontconfig.enable = true;
    fonts.packages = [ pkgs.dejavu_fonts ];
    virtualisation = {
      # Leave room for VKMS composition and the sampler alongside the
      # software rasterizers. Never measure the guests concurrently.
      cores = 6;
      memorySize = 4096;
      vlans = [ ];
      qemu.networkingOptions = lib.mkForce [ "-nic none" ];
      qemu.options = [
        "-vga none"
        "-display sdl,gl=on"
        "-full-screen"
        "-device virtio-gpu-gl-pci,xres=1280,yres=720"
      ];
    };
    environment.etc."motion-guest".text = deps.lavapipe;
    environment.systemPackages = programs;
    programs.bash.loginShellInit = ''
      if [ "$(tty)" = /dev/tty1 ] && [ "$USER" = pilot ]; then
        exec ${guest} --login >> "$HOME/login.log" 2>&1
      fi
    '';
  };
  test = pkgs.testers.runNixOSTest {
    name = "compositor-profile";
    qemu.package = pkgs.qemu;
    globalTimeout = 4 * (180 + 30 * rounds);
    nodes = {
      yambaru = node;
      niri = node;
      hyprland = node;
      vulkan = node;
    };
    testScript = ''
      from datetime import timedelta

      failed = []
      for name, vm in [("yambaru", yambaru), ("niri", niri), ("hyprland", hyprland), ("vulkan", vulkan)]:
          vm.wait_for_unit("multi-user.target", timeout=timedelta(seconds=60))
          try:
              vm.succeed("mountpoint -q /sys/kernel/debug || mount -t debugfs debugfs /sys/kernel/debug")
              vm.wait_for_file("/run/user/1000/motion.sock", timeout=timedelta(seconds=25))
              print(vm.succeed(f"${guest} {name} ${terminal} ${toString rounds}",
                               timeout=timedelta(seconds=${toString (105 + 30 * rounds)})))
              vm.copy_from_machine(f"/run/{name}.json")
          except Exception as error:
              print(f"[profile] {name} failed: {error}")
              print(vm.execute("tail -n 50 /home/pilot/login.log /home/pilot/workload/*.log")[1])
              failed.append(name)
          finally:
              vm.shutdown()
      if failed:
          raise RuntimeError(f"incomplete profiles: {failed}")
    '';
  };
in
if foreground then
  pkgs.writeShellApplication {
    name = "yambaru-native-profile";
    runtimeInputs = programs ++ [
      pkgs.systemd
      pkgs.coreutils
    ];
    text = ''
      export PYTHONPATH=${./.}:${../host}:${../vm}
      export YAMBARU_PROFILE_DRM=${lib.getLib pkgs.libdrm}/lib/libdrm.so.2
      export XKB_CONFIG_ROOT=${pkgs.xkeyboard_config}/share/X11/xkb
      export FONTCONFIG_FILE=${deps.testFonts}
      export YAMBARU_VERSIONS=${lib.escapeShellArg versions}
      exec ${python}/bin/python -sBP ${./.}/foreground.py ${terminal} ${toString rounds} "$@"
    '';
  }
else
  test.overrideTestDerivation (_: {
    # Re-evaluating the command is a new experiment, not a cache lookup.
    trial = toString builtins.currentTime;
    buildCommand = ''
      export HOME=$TMPDIR XDG_RUNTIME_DIR=$(mktemp -d)
      export LIBGL_ALWAYS_SOFTWARE=1 LP_NUM_THREADS=4
      export SDL_VIDEODRIVER=x11 __GLX_VENDOR_LIBRARY_NAME=mesa
      export LD_LIBRARY_PATH=${pkgs.mesa}/lib
      export __EGL_VENDOR_LIBRARY_DIRS=${pkgs.mesa}/share/glvnd/egl_vendor.d
      export LIBGL_DRIVERS_PATH=${pkgs.mesa}/lib/dri
      export LOGFILE=/dev/null
      mkdir -p "$out"
      ${pkgs.xvfb-run}/bin/xvfb-run -a -s "-screen 0 1280x720x24" \
        ${test.driver}/bin/nixos-test-driver -o "$out"
      echo ${lib.escapeShellArg versions} > "$out/versions.json"
      ${pkgs.python3}/bin/python -I ${./report.py} "$out" | tee "$out/comparison.tsv"
    '';
  })
