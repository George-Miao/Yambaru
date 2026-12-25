{ pkgs }:
let
  # Only the drag decision from George-Miao/nix-config's macbook-touchpad.patch.
  # Retire when upstream passes the S02 fast-start regression.
  libinput = pkgs.libinput.overrideAttrs (old: {
    patches = (old.patches or [ ]) ++ [ ./patches/libinput-3fg-drag.patch ];
  });
in
{
  inherit libinput;
  lavapipe = "${pkgs.mesa}/share/vulkan/icd.d/lvp_icd.x86_64.json";
  testTools = [
    pkgs.foot
    pkgs.weston
  ];
  testFonts = pkgs.makeFontsConf { fontDirectories = [ pkgs.dejavu_fonts ]; };
  buildTools = [
    pkgs.pkg-config
    pkgs.wayland-scanner.bin
  ];
  libraries = [
    libinput
    pkgs.libevdev
    pkgs.wayland
    pkgs.wayland-protocols
    pkgs.libxkbcommon
    pkgs.pixman
    pkgs.udev
    pkgs.seatd
    pkgs.libgbm
    pkgs.libdrm
    pkgs.vulkan-loader
    pkgs.pipewire
  ];
}
