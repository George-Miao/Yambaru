{ pkgs }:
pkgs.runCommandCC "yambaru-announce"
  {
    nativeBuildInputs = [ pkgs.pkg-config ];
    buildInputs = [
      pkgs.at-spi2-core
      pkgs.glib
    ];
  }
  ''
    mkdir -p "$out/libexec"
    $CC -std=c11 -Wall -Wextra -Werror ${./announce.c} \
      $(pkg-config --cflags --libs atk-bridge-2.0 atk glib-2.0) -o "$out/libexec/yambaru-announce"
  ''
