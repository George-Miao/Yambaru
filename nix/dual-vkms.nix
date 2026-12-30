{ pkgs }:
let
  topology = pkgs.writeShellScript "dual-vkms" ''
    set -eu
    mkdir /sys/kernel/config/vkms/dual
    cd /sys/kernel/config/vkms/dual
    for i in 1 2; do
      mkdir planes/p$i crtcs/c$i encoders/e$i connectors/v$i
      echo 1 > planes/p$i/type
      echo 1 > connectors/v$i/status
      ln -s "$PWD/crtcs/c$i" planes/p$i/possible_crtcs/c$i
      ln -s "$PWD/crtcs/c$i" encoders/e$i/possible_crtcs/c$i
      ln -s "$PWD/encoders/e$i" connectors/v$i/possible_encoders/e$i
    done
    echo 1 > enabled
    udevadm settle
  '';
in
{
  inherit topology;
  module = {
    # Configurable multi-CRTC VKMS requires the newer kernel in the same pin.
    boot.kernelPackages = pkgs.linuxPackages_latest;
    boot.kernelModules = [ "vkms" ];
    boot.extraModprobeConfig = "options vkms create_default_dev=0";
    system.extraDependencies = [ topology ];
  };
}
