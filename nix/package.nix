{ pkgs, deps }:
let
  inherit (pkgs) lib;
  manifest = builtins.fromTOML (builtins.readFile ../crates/yambaru/Cargo.toml);
  announce = import ./announce.nix { inherit pkgs; };
  # With -listenfd, upstream sends private display details to syslog.
  # Keep this child's logs on stderr under the launcher's control.
  satellite = pkgs.xwayland-satellite.overrideAttrs (old: {
    postPatch = old.postPatch + ''
      substituteInPlace src/main.rs \
        --replace-fail 'init_logger(!arg_data.listenfds.is_empty());' 'init_logger(false);'
    '';
  });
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
  # Shared only by the export, navigation and devices guests, not the installed package.
  fixture = pkgs.rustPlatform.buildRustPackage (
    package "yambaru-vkms-fixture" [
      "yambaru"
      "yam"
    ]
    // {
      buildFeatures = [ "yambaru/test-input" ];
      env.YAMBARU_LABEL_ATLAS = "${deps.labelAtlas}";
    }
  );
  daemon =
    portal:
    let
      programs = {
        YAMBARU_ATSPI = "${announce}/libexec/yambaru-announce";
        YAMBARU_LOCKER = "${pkgs.swaylock}/bin/swaylock";
        YAMBARU_XWAYLAND_SATELLITE = "${satellite}/bin/xwayland-satellite";
      }
      // lib.optionalAttrs (portal != null) {
        YAMBARU_PORTAL = "${portal}/libexec/yambaru-portal";
        YAMBARU_PORTAL_FRONTEND = "${pkgs.xdg-desktop-portal}/libexec/xdg-desktop-portal";
      };
    in
    pkgs.rustPlatform.buildRustPackage (
      package "yambaru" [
        "yambaru"
        "yam"
      ]
      // {
        passthru.withPortal = daemon;
        env = programs // {
          YAMBARU_LABEL_ATLAS = "${deps.labelAtlas}";
          # Only desktop children receive the PATH suffix. libxkbcommon already
          # embeds its xkeyboard-config root, so no session wrapper is needed.
          YAMBARU_DESKTOP_BIN = lib.makeBinPath [ pkgs.foot ];
        };

        # Exercise the installed ELF's own search path, not the devshell's.
        doInstallCheck = true;
        installCheckPhase = ''
          runHook preInstallCheck
          test -x "$out/bin/yam"
          for program in ${lib.escapeShellArgs (builtins.attrValues programs)}; do
            test -x "$program"
            grep -aFq "$program" "$out/bin/yambaru"
          done
          env -u LD_LIBRARY_PATH -u YAMBARU_LABEL_ATLAS -u YAMBARU_DESKTOP_BIN \
            ${lib.concatMapStringsSep " " (name: "-u ${name}") (builtins.attrNames programs)} \
            VK_DRIVER_FILES=${deps.lavapipe} "$out/bin/yambaru" --probe > probe.log
          cat probe.log
          grep -Fq 'libinput.path=${lib.getLib deps.libinput}/lib/libinput.so' probe.log
          grep -Fxq 'libinput.keyboard_reset=supported shim=libinput-key-reset' probe.log
          runHook postInstallCheck
        '';

        meta.mainProgram = "yambaru";
      }
    );
in
{
  inherit fixture;
  yambaru = daemon null;

  renderChecks = import ./render.nix {
    inherit pkgs deps common;
    daemon = fixture;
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
      env.YAMBARU_LABEL_ATLAS = "${deps.labelAtlas}";
      buildPhase = ''
        runHook preBuild
        export PATH="${deps.wlcs}/libexec/wlcs:$PATH"
        export CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS="$NIX_BUILD_CORES"
        export CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0
        cargo test --locked -p yambaru --lib --test session -- --nocapture
        # Re-exec the test binary on private listeners, never start an X server.
        cargo test --locked -p yambaru --bin yambaru -- --ignored --exact \
          native::launch::xwayland::tests::satellite_lifecycle --nocapture \
          > satellite.log 2>&1 || { cat satellite.log; exit 1; }
        cat satellite.log
        grep -Fq 'test result: ok. 1 passed;' satellite.log
        cargo run --locked --quiet -p xtask -- headless
        cargo run --locked --quiet -p xtask -- workspaces
        cargo run --locked --quiet -p xtask -- navigation
        cargo run --locked --quiet -p xtask -- desktop
        cargo run --locked --quiet -p xtask -- lock
        cargo run --locked --quiet -p xtask -- idle
        cargo run --locked --quiet -p xtask -- layer
        cargo run --locked --quiet -p xtask -- cast
        runHook postBuild
      '';
      doCheck = false;
      installPhase = ''touch "$out"'';
    }
  );
}
