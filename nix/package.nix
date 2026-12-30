{ pkgs, deps }:
let
  inherit (pkgs) lib;
  manifest = builtins.fromTOML (builtins.readFile ../crates/yambaru/Cargo.toml);
  announce = import ./announce.nix { inherit pkgs; };
  # Only the daemon's direct, non-replacing child uses this build. Never
  # install a replacement activation service for other desktop sessions.
  frontend =
    assert pkgs.xdg-desktop-portal.version == "1.22.1";
    pkgs.xdg-desktop-portal.overrideAttrs (old: {
      patches = (old.patches or [ ]) ++ [ ./patches/yambaru-portal-frontend.patch ];
    });
  # With -listenfd, upstream sends private display details to syslog.
  # Keep this child's logs on stderr under the launcher's control.
  satellite = pkgs.xwayland-satellite.overrideAttrs (old: {
    patches = (old.patches or [ ]) ++ [
      ./patches/xwayland-association.patch
      ./patches/xwayland-association-tests.patch
      ./patches/xwayland-association-sync-test.patch
      ./patches/xwayland-drop.patch
    ];
    # Run the in-process Wayland fixtures only. The upstream integration
    # suite needs a display server; our installed guest supplies its own.
    doCheck = true;
    cargoTestFlags = [
      "--locked"
      "--lib"
    ];
    checkFlags = [
      "--exact"
      "server::tests::association_input_state"
      "server::tests::association_unmap_then_leave"
      "server::tests::association_x11_first"
      "server::tests::association_wayland_first"
      "server::tests::association_before_map"
      "server::tests::association_remap_before_destroy"
      "server::tests::association_destroyed_surface"
      "server::tests::association_destroyed_buffer"
      "server::tests::association_explicit_sync"
      "server::tests::association_sync_lifetime"
      "server::tests::association_unmap_before_configure"
      "server::tests::quick_destroy_window_with_serial"
      "server::tests::toplevel_flow"
      "server::tests::popup_flow_simple"
      "server::tests::popup_window_changes_surface"
      "server::tests::fractional_scale_popup"
      "server::tests::popup_override_redirect_never_focused_nor_offered"
      "server::tests::override_redirect_window_after_toplevel_close"
      "server::tests::last_activated_toplevel_is_focused"
      "server::tests::reconfigure_popup_after_map"
      "server::tests::pass_through_globals"
      "xstate::xdnd::tests::position_scales_before_rounding_and_respects_the_root_offset"
      "xstate::xdnd::tests::stale_acceptance_cannot_approve_the_last_motion"
      "xstate::xdnd::body::tests::drains_partial_writes_without_publishing_them"
      "xstate::xdnd::body::tests::waits_for_eof_at_exact_limit"
      "xstate::xdnd::body::tests::rejects_empty_body"
      "xstate::xdnd::body::tests::rejects_excess_before_eof"
      "xstate::xdnd::body::tests::rejects_late_byte_at_hard_cap"
      "xstate::xdnd::writer::tests::resumes_partial_writes_until_exact_limit_then_eof"
      "xstate::xdnd::writer::tests::reports_disconnected_reader"
      "xstate::xdnd::writer::tests::rejects_empty_and_oversized_properties_without_writing"
      "xstate::xdnd::property::tests::rejects_partial_or_byte_encoded_targets"
      "xstate::xdnd::property::tests::requires_complete_bytes_of_the_requested_type"
    ];
    postPatch = old.postPatch + ''
      cp ${./xwayland/xdnd.rs} src/xstate/xdnd.rs
      mkdir -p src/xstate/xdnd
      cp ${./xwayland/drag.rs} src/server/drag.rs
      cp ${./xwayland/xdnd/body.rs} src/xstate/xdnd/body.rs
      cp ${./xwayland/xdnd/outgoing.rs} src/xstate/xdnd/outgoing.rs
      cp ${./xwayland/xdnd/property.rs} src/xstate/xdnd/property.rs
      cp ${./xwayland/xdnd/writer.rs} src/xstate/xdnd/writer.rs
      # Only the destination can retire a dropped offer. SCTK 0.20.0
      # otherwise destroys it on the next wl_data_device.enter.
      patch -d "$cargoDepsCopy/source-registry-0/smithay-client-toolkit-0.20.0" \
        -p1 < ${./patches/sctk-dropped-offer.patch}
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
        YAMBARU_SHORTCUT_PORTAL = "${portal}/libexec/yambaru-portal-shortcuts";
        YAMBARU_PORTAL_FRONTEND = "${frontend}/libexec/xdg-desktop-portal";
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
        # Both helpers re-exec the test binary on private descriptors.
        # Neither starts an X server nor opens a real input device.
        cargo test --locked -p yambaru --bin yambaru -- --ignored --exact \
          native::launch::xwayland::tests::satellite_lifecycle \
          native::launch::assist::tests::private_assistance --nocapture --test-threads=1 \
          > supervisors.log 2>&1 || { cat supervisors.log; exit 1; }
        cat supervisors.log
        grep -Fq 'test result: ok. 2 passed;' supervisors.log
        cargo test --locked -p yambaru-wayland --lib -- \
          session::native::tests::desktop::assist:: session::keyboard::tests::assist:: \
          --test-threads=1 > assistance.log 2>&1 || { cat assistance.log; exit 1; }
        cat assistance.log
        grep -Fq 'one_navigation_pair_bypasses_quit_and_uses_only_the_original_resources ... ok' assistance.log
        grep -Fq 'only_an_open_desktop_can_fire_assistance_not_the_public_workspace_lab ... ok' assistance.log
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
