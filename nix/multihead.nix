{
  pkgs,
  deps,
  suite,
}:
let
  runtime = "/run/dual-render";
  topology = pkgs.writeShellScript "dual-vkms" ''
    set -eu
    mkdir /sys/kernel/config/vkms/dual
    cd /sys/kernel/config/vkms/dual
    for i in 1 2; do
      mkdir planes/p$i crtcs/c$i encoders/e$i connectors/v$i
      echo 1 > planes/p$i/type
      echo 1 > connectors/v$i/status
      ln -s "$PWD/crtcs/c$i" planes/p$i/possible_crtcs/c$i
      ln -s "$PWD/crtcs/c$i" encoders/e$i/possible_crtcs/c$i
      ln -s "$PWD/encoders/e$i" connectors/v$i/possible_encoders/e$i
    done
    echo 1 > enabled
    udevadm settle
  '';
  run = pkgs.writeShellScript "dual-render" ''
    set -eu
    export LIBSEAT_BACKEND=logind
    export XDG_RUNTIME_DIR=${runtime} WAYLAND_DISPLAY=yambaru-0
    export YAMBARU_RENDER_KVM=1 YAMBARU_RENDER_VKMS=1
    export YAMBARU_LAVAPIPE=${deps.lavapipe}
    export YAMBARU_VALIDATION=${deps.validation}
    export VK_DRIVER_FILES="$YAMBARU_LAVAPIPE" VK_LAYER_PATH="$YAMBARU_VALIDATION"
    export VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation
    export VK_LAYER_VALIDATE_SYNC=1 VK_LOADER_DEBUG=layer
    exec > "$XDG_RUNTIME_DIR/results" 2>&1
    publish() {
      echo "$2" > "$XDG_RUNTIME_DIR/$1.tmp"
      mv "$XDG_RUNTIME_DIR/$1.tmp" "$XDG_RUNTIME_DIR/$1"
    }
    publish session "$XDG_SESSION_ID"
    read -r start < /run/start-render
    rc=0
    ${suite} --ignored --exact dual_vkms --nocapture --test-threads=1 || rc=$?
    publish exit "$rc"
    # Keep the real seat active until the VM has collected the result.
    read -r stop < /run/start-render
  '';
in
pkgs.testers.runNixOSTest {
  name = "yambaru-multihead";
  nodes.machine = {
    # Configurable multi-CRTC VKMS requires the newer kernel in the same pin.
    boot.kernelPackages = pkgs.linuxPackages_latest;
    boot.kernelModules = [ "vkms" ];
    boot.extraModprobeConfig = "options vkms create_default_dev=0";
    system.extraDependencies = [ topology ];
    virtualisation.cores = 2;
    virtualisation.memorySize = 2048;
    users.users.renderer.isNormalUser = true;
    services.getty.autologinUser = "renderer";
    systemd.tmpfiles.rules = [
      "p /run/start-render 0644 root root -"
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
    limit = timedelta(seconds=45)
    heads = "/sys/bus/faux/devices/dual/drm/card*/card*-Virtual-*/status"
    connector = "/sys/kernel/config/vkms/dual/connectors/v2/status"

    def expect_heads(connected: int) -> None:
        print(machine.succeed(f"grep -H . {heads}"))
        machine.succeed(f"test $(grep -hx connected {heads} | wc -l) -eq {connected}")
        machine.succeed(f"test $(grep -hx disconnected {heads} | wc -l) -eq {2 - connected}")

    def wait_for(marker: str) -> None:
        machine.wait_until_succeeds(f"test -f {root}/{marker} || test -f {root}/exit", timeout=limit)
        machine.succeed(f"test -f {root}/{marker}")

    machine.wait_for_unit("multi-user.target")
    machine.wait_for_file(f"{root}/session", timeout=limit)
    machine.succeed(f'test "$(loginctl show-seat seat0 -p ActiveSession --value)" = "$(cat {root}/session)"')
    machine.succeed("${topology}")
    expect_heads(2)
    machine.succeed("echo start > /run/start-render", timeout=limit)
    try:
        wait_for("client-ready")
        machine.succeed(f"echo 2 > {connector}; udevadm settle")
        expect_heads(1)
        wait_for("client-survived")
        machine.succeed(f"echo 1 > {connector}; udevadm settle")
        expect_heads(2)
        wait_for("exit")
        machine.succeed(f"grep -qx 0 {root}/exit")
    finally:
        output = machine.succeed(f"cat {root}/results")
        print(output)
    assert 'Inserted device layer "VK_LAYER_KHRONOS_validation"' in output
    for diagnostic in ("VUID-", "Validation Error", "SYNC-HAZARD", "ERROR: [Loader"):
        assert diagnostic not in output, diagnostic
    assert "dual VKMS: two heads, survivor and replacement presented" in output
    assert "dual VKMS: HDR and auto fell back to SDR (Edid) through replug" in output
    assert "test result: ok. 1 passed; 0 failed; 0 ignored" in output
  '';
}
