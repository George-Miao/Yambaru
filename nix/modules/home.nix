{ yambaru }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.wayland.windowManager.yambaru;
in
{
  options.wayland.windowManager.yambaru = {
    enable = lib.mkEnableOption "Yambaru's SDR Wayland desktop";
    package = lib.mkOption {
      type = lib.types.nullOr lib.types.package;
      default = yambaru;
      defaultText = lib.literalExpression "yambaru.packages.x86_64-linux.yambaru";
      description = ''
        Yambaru package, or null to use a system installation.
        Unlocking requires a system PAM service for swaylock. On NixOS,
        the programs.yambaru module provides it when enabled.
      '';
    };
    settings = import ./settings.nix { inherit lib; };
  };

  config = lib.mkIf cfg.enable (
    lib.mkMerge [
      (lib.mkIf (cfg.package != null) {
        home.packages = [
          cfg.package
          (import ../session.nix {
            inherit pkgs;
            yambaru = cfg.package;
          })
        ];
      })
      (lib.mkIf (cfg.settings != null) {
        xdg.configFile."yambaru/config.toml".source =
          (pkgs.formats.toml { }).generate "yambaru-config.toml"
            cfg.settings;
      })
    ]
  );
}
