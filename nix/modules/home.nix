{ yambaru }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.wayland.windowManager.yambaru;
  # The structured JSON used by the TOML generator coerces an attribute
  # set with an outPath into a single string. Write connector keys as
  # individual quoted TOML strings instead. JSON and TOML use the same
  # escapes for these control-free names.
  settingsFile =
    let
      groups = cfg.settings.desktop.workspace_groups or null;
      base = (pkgs.formats.toml { }).generate "yambaru-config.toml" (
        if groups == null then
          cfg.settings
        else
          cfg.settings
          // {
            desktop = removeAttrs cfg.settings.desktop [ "workspace_groups" ];
          }
      );
      names = lib.mapAttrsToList (
        name: group: "${builtins.toJSON name} = ${builtins.toJSON group}"
      ) groups;
    in
    if groups == null then
      base
    else
      pkgs.concatText "yambaru-config.toml" [
        base
        (pkgs.writeText "workspace-groups.toml" ''

          [desktop.workspace_groups]
          ${lib.concatStringsSep "\n" names}
        '')
      ];
in
{
  options.wayland.windowManager.yambaru = {
    enable = lib.mkEnableOption "Yambaru's Wayland desktop";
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
        xdg.configFile."yambaru/config.toml".source = settingsFile;
      })
    ]
  );
}
