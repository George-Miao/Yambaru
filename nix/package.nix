{ pkgs, deps }:
let
  inherit (pkgs) lib;
  manifest = builtins.fromTOML (builtins.readFile ../crates/yambaru/Cargo.toml);
  common = {
    inherit (manifest.package) version;
    src = lib.fileset.toSource {
      root = ../.;
      fileset = lib.fileset.unions [
        ../Cargo.toml
        ../Cargo.lock
        ../crates
        ../tests/color
        ../tests/harness
        ../tests/native
        ../tests/render
        ../tests/traces
        ../tests/wlcs
        ../xtask
      ];
    };
    cargoLock.lockFile = ../Cargo.lock;
    nativeBuildInputs = deps.buildTools;
    buildInputs = deps.libraries;
  };
  package =
    pname: names:
    let
      flags = [
        "--locked"
      ]
      ++ lib.concatMap (name: [
        "--package"
        name
      ]) names;
    in
    common
    // {
      inherit pname;
      cargoBuildFlags = flags;
      cargoTestFlags = flags;
    };
in
{
  yambaru = pkgs.rustPlatform.buildRustPackage (
    package "yambaru" [
      "yambaru"
      "yam"
    ]
    // {
      # Exercise the installed ELF's own search path, not the devshell's.
      doInstallCheck = true;
      installCheckPhase = ''
        runHook preInstallCheck
        test -x "$out/bin/yam"
        env -u LD_LIBRARY_PATH VK_DRIVER_FILES=${deps.lavapipe} "$out/bin/yambaru" --probe > probe.log
        cat probe.log
        grep -Fq 'libinput.path=${lib.getLib deps.libinput}/lib/libinput.so' probe.log
        runHook postInstallCheck
      '';

      meta.mainProgram = "yambaru";
    }
  );

  renderChecks = import ./render.nix {
    inherit pkgs deps common;
    # Only the export guest can bind software Vulkan to VKMS.
    daemon = pkgs.rustPlatform.buildRustPackage (
      package "yambaru-export-fixture" [
        "yambaru"
        "yam"
      ]
      // {
        buildFeatures = [ "yambaru/test-input" ];
      }
    );
  };

  nativeClients = pkgs.rustPlatform.buildRustPackage (
    package "yambaru-native-clients" [ "yambaru-native-clients" ]
  );

  headless = pkgs.rustPlatform.buildRustPackage (
    common
    // {
      pname = "yambaru-headless";
      nativeBuildInputs = deps.buildTools ++ deps.testTools;
      env.YAMBARU_TEST_FONTS = "${deps.testFonts}";
      buildPhase = ''
        runHook preBuild
        export PATH="${deps.wlcs}/libexec/wlcs:$PATH"
        export CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS="$NIX_BUILD_CORES"
        export CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0
        cargo test --locked -p yambaru --lib --test session -- --nocapture
        cargo run --locked --quiet -p xtask -- headless
        runHook postBuild
      '';
      doCheck = false;
      installPhase = ''touch "$out"'';
    }
  );
}
