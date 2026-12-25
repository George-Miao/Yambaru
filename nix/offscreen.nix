{
  pkgs,
  deps,
  common,
}:
let
  # The builder has no /dev/udmabuf. Compile the libtest executables here,
  # then exercise real DMA-BUF export/import against the guest kernel.
  fixtures = pkgs.rustPlatform.buildRustPackage (
    common
    // {
      pname = "yambaru-offscreen-tests";
      nativeBuildInputs = deps.buildTools ++ [ pkgs.jq ];
      buildPhase = ''
        runHook preBuild
        export CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS="$NIX_BUILD_CORES"
        cargo build --release --locked -p xtask
        cargo test --release --locked -p yambaru-render --lib --test offscreen --test retirement \
          --no-run --message-format=json-render-diagnostics > suites.json
        runHook postBuild
      '';
      doCheck = false;
      installPhase = ''
        install -Dm755 target/release/xtask "$out/bin/xtask"
        jq -r 'select(.executable != null) | [.target.name, .executable] | @tsv' suites.json |
          while read -r name executable; do
            install -Dm755 "$executable" "$out/libexec/$name"
          done
      '';
    }
  );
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
    machine.wait_for_unit("multi-user.target")
    machine.succeed("udevadm settle")
    print(machine.succeed("su - renderer -c ${run}", timeout=90))
  '';
}
