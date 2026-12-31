{
  description = "Yambaru Wayland compositor";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/0e38b80e89954d74990f056730ca713b6d95cdd6";
    devshell.url = "github:numtide/devshell";
    devshell.inputs.nixpkgs.follows = "nixpkgs";
    rust-overlay.url = "github:oxalica/rust-overlay/5c68049ceaec8a437a9b51c325e2f6fd40dedd94";
    rust-overlay.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs =
    {
      self,
      nixpkgs,
      devshell,
      rust-overlay,
      ...
    }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs {
        inherit system;
        overlays = [ devshell.overlays.default ];
      };
      deps = import ./nix/dependencies.nix { inherit pkgs; };
      inherit (import ./nix/package.nix { inherit pkgs deps; })
        yambaru
        fixture
        headless
        nativeClients
        renderChecks
        ;
      nativeTool =
        {
          name,
          entry,
          files ? [ ],
          programs,
        }:
        let
          scripts = pkgs.lib.fileset.toSource {
            root = ./tests/host;
            fileset = pkgs.lib.fileset.unions (
              [
                ./tests/host/runner.py
                ./tests/host/smoke.py
              ]
              ++ files
            );
          };
        in
        pkgs.writeShellApplication {
          name = "yambaru-native-${name}";
          runtimeInputs = [
            pkgs.systemd
            pkgs.coreutils
            pkgs.foot
            yambaru
          ]
          ++ programs;
          text = ''
            export FONTCONFIG_FILE=${deps.testFonts}
            export XKB_CONFIG_ROOT=${pkgs.xkeyboard_config}/share/X11/xkb
            exec ${pkgs.python3}/bin/python3 -I -B ${scripts}/${entry} "$@"
          '';
        };
      session = import ./nix/session.nix { inherit pkgs yambaru; };
      nixosModule = import ./nix/modules/nixos.nix { inherit yambaru; };
      homeModule = import ./nix/modules/home.nix { inherit yambaru; };
      sessionChecks = import ./tests/session {
        inherit
          pkgs
          yambaru
          session
          nixosModule
          homeModule
          ;
        inherit (deps) libinput;
        clients = nativeClients;
      };
    in
    {
      devShells.${system}.default = import ./nix/shell.nix {
        inherit pkgs deps;
        rustfmt = (rust-overlay.lib.mkRustBin { } pkgs).nightly."2026-12-16".rustfmt;
      };
      nixosModules.yambaru = nixosModule;
      homeManagerModules.yambaru = homeModule;
      packages.${system} = {
        inherit yambaru;
        default = yambaru;
        yambaru-session = session;
        native-smoke = nativeTool {
          name = "smoke";
          entry = "runner.py";
          programs = [ nativeClients ];
        };
        native-trial = nativeTool {
          name = "trial";
          entry = "trial.py";
          files = [
            ./tests/host/trial.py
            ./tests/host/trial_profile.py
          ];
          programs = [
            pkgs.wpaperd
            pkgs.waybar
          ];
        };
      };
      checks.${system} =
        renderChecks
        // sessionChecks
        // {
          inherit yambaru;
          yambaru-headless = headless;
          yambaru-hdr-readings = pkgs.runCommand "yambaru-hdr-readings" { } ''
            ln -s ${./tests/host/hdr.py} hdr.py
            ln -s ${./tests/host/test_hdr.py} test_hdr.py
            ${pkgs.python3}/bin/python3 -I -B -m unittest discover -s . -p test_hdr.py
            touch "$out"
          '';
          yambaru-native-smoke = import ./tests/host/vm.nix {
            inherit pkgs yambaru;
            native = self.packages.${system}.native-smoke;
          };
          yambaru-native-trial = import ./tests/host/vm.nix {
            inherit pkgs yambaru;
            native = self.packages.${system}.native-trial;
            trial = true;
          };
          yambaru-vm = import ./tests/vm {
            inherit pkgs yambaru;
            inherit (deps) libinput;
            native = true;
            clients = nativeClients;
          };
          yambaru-desktop-vm = import ./tests/vm {
            inherit pkgs yambaru;
            inherit (deps) libinput;
            desktop = true;
            clients = nativeClients;
          };
          yambaru-navigation-vm = import ./tests/vm {
            inherit pkgs;
            inherit (deps) libinput;
            yambaru = fixture;
            native = true;
            navigation = true;
            clients = nativeClients;
          };
          yambaru-devices-vm = import ./tests/vm {
            inherit pkgs;
            inherit (deps) libinput;
            yambaru = fixture;
            native = true;
            devices = true;
            clients = nativeClients;
          };
        };
    };
}
