{
  pkgs,
  deps,
  common,
  daemon,
}:
let
  # Builders have no display, seat or DMA-BUF devices. Compile once, without
  # executing any of the privileged-environment tests outside their guests.
  fixtures = pkgs.rustPlatform.buildRustPackage (
    common
    // {
      pname = "yambaru-render-fixtures";
      nativeBuildInputs = deps.buildTools ++ [ pkgs.jq ];
      buildPhase = ''
        runHook preBuild
        export CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS="$NIX_BUILD_CORES"
        cargo build --release --locked -p xtask
        cargo test --release --locked -p yambaru-render -p yambaru-wayland \
          -p yambaru-render-tests -p yambaru-color-tests \
          --tests --no-run --message-format=json-render-diagnostics > suites.json
        # Use exactly the operator's client, without the test server's features.
        cargo build --release --locked -p yambaru-render-tests --bin yambaru-patches
        runHook postBuild
      '';
      doCheck = false;
      installPhase = ''
        install -Dm755 target/release/xtask "$out/bin/xtask"
        install -Dm755 target/release/yambaru-patches "$out/libexec/yambaru-patches"
        jq -r 'select(.profile.test and .executable != null and .target.kind != ["bin"]) | [.target.name, .executable] | @tsv' suites.json |
          while read -r name executable; do
            install -Dm755 "$executable" "$out/libexec/$name"
          done
      '';
    }
  );
  tests = "${fixtures}/libexec";
  westonClient = pkgs.writeShellScript "test-weston-presentation" ''
    set -eu
    ${tests}/weston --ignored --exact feedback --nocapture > "$XDG_RUNTIME_DIR/feedback" 2>&1
  '';
  validation = ''
    validated() {
      "$@" --nocapture --test-threads=1 > results 2>&1 || { cat results; exit 1; }
      cat results
      grep -Eq 'test result: ok\. [1-9][0-9]* passed; 0 failed; 0 ignored' results
      grep -Fq 'Inserted device layer "VK_LAYER_KHRONOS_validation"' results
      if grep -E 'Validation Error|VUID-|SYNC-HAZARD|ERROR: \[Loader' results; then exit 1; fi
    }
  '';
  wire = pkgs.writeShellScript "test-wire" ''
    set -eu
    XDG_RUNTIME_DIR=$(mktemp -d)
    export XDG_RUNTIME_DIR XDG_CACHE_HOME="$XDG_RUNTIME_DIR"
    export FONTCONFIG_FILE=${deps.testFonts}
    mkdir "$XDG_CACHE_HOME/yambaru-test-fonts"
    ${pkgs.weston}/bin/weston --backend=headless --renderer=pixman --no-config \
      --idle-time=0 --socket=wire-host -- ${westonClient}
    cat "$XDG_RUNTIME_DIR/feedback"
    grep -Fq 'test result: ok. 1 passed;' "$XDG_RUNTIME_DIR/feedback"

    ${validation}
    validated ${tests}/yambaru_wayland session::buffer::tests:: --include-ignored
    grep -Fq 'explicit_points_cross_independent_drm_handles' results
    validated ${tests}/wire --ignored --exact presentation
    grep -Fq 'guest LINEAR DMA-BUF: delayed producer, released twice across two uses' results
    grep -Fq 'guest sync_file: independent acquire and release verified' results
    validated ${tests}/wire --ignored --exact baseline
    samples='[1-9][0-9]{2,}'
    pair='\[[0-9]+, [0-9]+\]'
    counts="frame_n=$samples input_n=$samples gpu_n=$samples missed=[0-9]+"
    timings="input_delay_us=$pair prepare_us=$pair record_us=$pair submit_us=$pair gpu_us=$pair"
    test "$(grep -c '^steady synthetic head=' results)" -eq 2
    for head in 0 1; do
      grep -Exq "steady synthetic head=$head $counts $timings" results
    done
  '';
in
{
  yambaru-color =
    pkgs.runCommand "yambaru-color"
      {
        YAMBARU_LAVAPIPE = deps.lavapipe;
        YAMBARU_VALIDATION = deps.validation;
        VK_DRIVER_FILES = deps.lavapipe;
        VK_LAYER_PATH = deps.validation;
        VK_INSTANCE_LAYERS = "VK_LAYER_KHRONOS_validation";
        VK_LAYER_VALIDATE_SYNC = "1";
        VK_LOADER_DEBUG = "layer";
      }
      ''
        ${validation}
        export XDG_RUNTIME_DIR=$(mktemp -d)
        validated ${tests}/optical --include-ignored
        validated ${tests}/wire --ignored --exact mixed_color
        grep -Fq 'mixed color: tagged, captured and restored' results
        touch "$out"
      '';
  yambaru-export = import ./export.nix {
    inherit pkgs deps daemon;
    client = "${tests}/export";
    patches = "${tests}/yambaru-patches";
  };
  yambaru-offscreen = import ./offscreen.nix { inherit pkgs deps fixtures; };
  yambaru-wire = import ./wire.nix {
    inherit pkgs deps;
    runner = wire;
  };
  yambaru-multihead = import ./multihead.nix {
    inherit pkgs deps;
    suite = "${tests}/kms";
  };
}
