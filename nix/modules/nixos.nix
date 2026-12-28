{ yambaru }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.yambaru;
  portal = import ../portal.nix { inherit pkgs; };
  package = if cfg.portals.enable then cfg.package.withPortal portal else cfg.package;
  session = import ../session.nix {
    inherit pkgs;
    yambaru = package;
  };
in
{
  options.programs.yambaru = {
    enable = lib.mkEnableOption "the selectable Yambaru SDR Wayland session and swaylock PAM service";
    portals.enable = lib.mkEnableOption "Yambaru's monitor sharing portal" // {
      description = ''
        Register the ScreenCast backend for Yambaru sessions only. Requires
        Yambaru, XDG desktop portals, D-Bus, PipeWire and WirePlumber. Also
        set desktop.screencast in the user's profile to allow requests.
        When using Home Manager, set wayland.windowManager.yambaru.package
        to null to use this system installation.
      '';
    };
    package = lib.mkOption {
      type = lib.types.package;
      default = yambaru;
      defaultText = lib.literalExpression "yambaru.packages.x86_64-linux.yambaru";
      description = ''
        Package providing the Yambaru compositor and yam client.
        When portals are enabled the package must provide withPortal.
      '';
    };
  };

  config = lib.mkMerge [
    (lib.mkIf cfg.portals.enable {
      assertions = [
        {
          assertion = cfg.enable;
          message = "programs.yambaru.portals.enable requires programs.yambaru.enable.";
        }
        {
          assertion = config.xdg.portal.enable;
          message = "programs.yambaru.portals.enable requires xdg.portal.enable.";
        }
        {
          assertion = config.services.dbus.enable;
          message = "programs.yambaru.portals.enable requires services.dbus.enable.";
        }
        {
          assertion = config.services.pipewire.enable;
          message = "programs.yambaru.portals.enable requires services.pipewire.enable.";
        }
        {
          assertion = config.services.pipewire.wireplumber.enable;
          message = "programs.yambaru.portals.enable requires services.pipewire.wireplumber.enable.";
        }
      ];
    })
    (lib.mkIf cfg.enable {
      environment.systemPackages = [
        package
        session
      ];
      services.displayManager.sessionPackages = [ session ];
      security.pam.services.swaylock = { };
      xdg.portal = lib.mkIf cfg.portals.enable {
        extraPortals = [ portal ];
        config.yambaru."org.freedesktop.impl.portal.ScreenCast" = [ "yambaru" ];
      };
    })
  ];
}
