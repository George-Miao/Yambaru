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
        headless
        nativeClients
        renderChecks
        ;
    in
    {
      devShells.${system}.default = import ./nix/shell.nix {
        inherit pkgs deps;
        rustfmt = (rust-overlay.lib.mkRustBin { } pkgs).nightly."2026-12-16".rustfmt;
      };
      packages.${system} = {
        inherit yambaru;
        default = yambaru;
      };
      checks.${system} = renderChecks // {
        inherit yambaru;
        yambaru-headless = headless;
        yambaru-vm = import ./tests/vm {
          inherit pkgs yambaru;
          inherit (deps) libinput;
          native = true;
          clients = nativeClients;
        };
      };
    };
}
