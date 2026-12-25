{
  pkgs,
  deps,
  fixtures,
}:
let
  run = pkgs.writeShellScript "yambaru-offscreen" ''
    export YAMBARU_LAVAPIPE=${deps.lavapipe}
    export YAMBARU_VALIDATION=${deps.validation}
    exec ${fixtures}/bin/xtask offscreen ${fixtures}/libexec
  '';
in
pkgs.testers.runNixOSTest {
  name = "yambaru-offscreen";
  nodes.machine = {
    system.extraDependencies = [ run ];
    virtualisation.memorySize = 2048;
    virtualisation.cores = 2;
    users.users.renderer.isNormalUser = true;
    services.udev.extraRules = ''
      KERNEL=="udmabuf", OWNER="renderer", MODE="0600"
    '';
  };
  testScript = ''
    from datetime import timedelta

    machine.wait_for_unit("multi-user.target")
    machine.succeed("udevadm settle")
    print(machine.succeed("su - renderer -c ${run}", timeout=timedelta(seconds=90)))
  '';
}
