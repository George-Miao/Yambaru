{
  pkgs,
  deps,
  daemon,
  client,
  patches,
}:
let
  runtime = "/run/export";
  python = pkgs.python3.withPackages (p: [ p.pillow ]);
  run = pkgs.writeShellScript "export-session" ''
    set -eu
    export LIBSEAT_BACKEND=logind
    export XDG_RUNTIME_DIR=${runtime} WAYLAND_DISPLAY=yambaru-0
    export YAMBARU_RENDER_KVM=1 YAMBARU_RENDER_VKMS=1
    export YAMBARU_LAVAPIPE=${deps.lavapipe} YAMBARU_VALIDATION=${deps.validation}
    export VK_DRIVER_FILES="$YAMBARU_LAVAPIPE" VK_LAYER_PATH="$YAMBARU_VALIDATION"
    export VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation
    export VK_LAYER_VALIDATE_SYNC=1 VK_LOADER_DEBUG=layer
    export PATH=${daemon}/bin:$PATH
    cd "$XDG_RUNTIME_DIR"
    exec > results 2>&1
    echo "$XDG_SESSION_ID" > session.tmp
    mv session.tmp session
    read -r connector < /run/start-export
    rc=0
    ${python}/bin/python -u ${../tests/export/guest.py} ${client} ${patches} "$connector" || rc=$?
    echo "$rc" > exit.tmp
    mv exit.tmp exit
    # Keep this PAM session active until the test driver collects its log.
    read -r stop < /run/start-export
  '';
in
pkgs.testers.runNixOSTest {
  name = "yambaru-export";
  nodes.machine = {
    boot.kernelPackages = pkgs.linuxPackages_latest;
    boot.kernelModules = [ "vkms" ];
    boot.extraModprobeConfig = "options vkms create_default_dev=0";
    virtualisation.cores = 2;
    virtualisation.memorySize = 2048;
    users.users.renderer.isNormalUser = true;
    services.getty.autologinUser = "renderer";
    systemd.tmpfiles.rules = [
      "p /run/start-export 0644 root root -"
      "d ${runtime} 0700 renderer users -"
    ];
    programs.bash.loginShellInit = ''
      if [ "$(tty)" = /dev/tty1 ] && [ "$USER" = renderer ]; then
        exec ${run}
      fi
    '';
  };
  testScript = ''
    from datetime import timedelta

    root = "${runtime}"
    limit = timedelta(seconds=60)
    card = "/sys/kernel/config/vkms/export"
    machine.wait_for_unit("multi-user.target")
    machine.wait_for_file(f"{root}/session", timeout=limit)
    machine.succeed(f'test "$(loginctl show-seat seat0 -p ActiveSession --value)" = "$(cat {root}/session)"')
    def connectors() -> set[str]:
        return set(machine.succeed("find /sys/class/drm -name 'card*-Virtual-*' -printf '%f\\n'").splitlines())

    before = connectors()
    machine.succeed(f"""
      set -eu
      mkdir {card}
      cd {card}
      mkdir planes/p crtcs/c encoders/e connectors/v
      echo 1 > planes/p/type
      echo 1 > connectors/v/status
      ln -s "$PWD/crtcs/c" planes/p/possible_crtcs/c
      ln -s "$PWD/crtcs/c" encoders/e/possible_crtcs/c
      ln -s "$PWD/encoders/e" connectors/v/possible_encoders/e
      echo 1 > enabled
      udevadm settle
    """)
    output, = connectors() - before
    connector = output.split("-", 1)[1]
    machine.succeed(f"grep -qx connected /sys/class/drm/{output}/status && echo {connector} > /run/start-export", timeout=limit)
    try:
        # Run the patches and window reload probes before the unplug test.
        machine.wait_until_succeeds(
            f"test -f {root}/detach || test -f {root}/exit", timeout=timedelta(seconds=120)
        )
        machine.succeed(f"test -f {root}/detach")
        machine.succeed(f"echo 2 > {card}/connectors/v/status; udevadm settle")
        machine.wait_for_file(f"{root}/exit", timeout=limit)
        machine.succeed(f"grep -qx 0 {root}/exit")
    finally:
        output = machine.succeed(f"cat {root}/results")
        print(output)
    assert "patches: refused unsupported color management" in output
    assert "patches: stable SDR editor before, during and after the PQ ramp" in output
    assert "patches: six private exports, live 203 -> 400 -> 203 on SDR/XR24 EDID fallback" in output
    assert "window scene: accepted, retained and replaced pipeline verified" in output
    for fps in (5, 2):
        proof, = (line for line in output.splitlines() if line.startswith(f"background fps={fps} hidden_ms="))
        assert proof.endswith(" restored"), proof
    assert "armed=False: 0 owner-only exports, 0 responses" in output
    assert "armed=True: 2 owner-only exports, 4 responses" in output
  '';
}
