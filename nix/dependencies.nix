{ pkgs }:
let
  # Only the drag decision from George-Miao/nix-config's macbook-touchpad.patch.
  # Retire when upstream passes the three-finger fast-start regression.
  libinput = pkgs.libinput.overrideAttrs (old: {
    patches = (old.patches or [ ]) ++ [
      ./patches/libinput-3fg-drag.patch
      # Preserve keyboard and touchscreen resets before device hangup.
      ./patches/libinput-key-reset.patch
    ];
  });
in
{
  inherit libinput;
  # Scoped to the conformance runner. Keep fixture fixes off the user's system.
  wlcs = pkgs.wlcs.overrideAttrs (old: {
    patches = (old.patches or [ ]) ++ [ ./patches/wlcs-headless-fixtures.patch ];
  });
  lavapipe = "${pkgs.mesa}/share/vulkan/icd.d/lvp_icd.x86_64.json";
  validation = "${pkgs.vulkan-validation-layers}/share/vulkan/explicit_layer.d";
  testTools = [
    pkgs.foot
    pkgs.weston
  ];
  # Only explicit workspace sessions need this data. FreeType and the source
  # font are build inputs, not runtime dependencies of the compositor.
  labelAtlas =
    pkgs.runCommandCC "yambaru-labels"
      {
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [ pkgs.freetype ];
      }
      ''
        $CC -std=c11 -Wall -Wextra -Werror ${./label-atlas.c} -o label-atlas $(pkg-config --cflags --libs freetype2)
        ./label-atlas ${pkgs.dejavu_fonts}/share/fonts/truetype/DejaVuSansMono.ttf > "$out"
      '';
  # No includes: neither /etc/fonts nor user font directories are test inputs.
  testFonts = pkgs.writeText "yambaru-test-fonts.conf" ''
    <?xml version="1.0"?>
    <!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
    <fontconfig>
      <dir>${pkgs.dejavu_fonts}/share/fonts</dir>
      <cachedir prefix="xdg">yambaru-test-fonts</cachedir>
      <alias>
        <family>monospace</family>
        <prefer><family>DejaVu Sans Mono</family></prefer>
      </alias>
    </fontconfig>
  '';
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
