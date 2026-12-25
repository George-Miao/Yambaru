{
  description = "Yambaru Wayland compositor";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/0e38b80e89954d74990f056730ca713b6d95cdd6";
    devshell.url = "github:numtide/devshell";
    devshell.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs =
    { nixpkgs, devshell, ... }:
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
        offscreen
        ;
    in
    {
      devShells.${system}.default = import ./nix/shell.nix { inherit pkgs deps; };
      packages.${system} = {
        inherit yambaru;
        default = yambaru;
      };
      checks.${system} = {
        inherit yambaru;
        yambaru-headless = headless;
        yambaru-offscreen = offscreen;
        yambaru-vm = import ./tests/vm {
          inherit pkgs yambaru;
          inherit (deps) libinput;
          native = true;
          clients = nativeClients;
        };
      };
    };
}
