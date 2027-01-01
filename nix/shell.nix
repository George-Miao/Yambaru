{
  pkgs,
  deps,
  rustfmt,
}:
let
  inherit (pkgs) lib;
  headers = map lib.getDev deps.libraries ++ [
    deps.wlcs
    pkgs.wayland-scanner.dev
  ];
  libraries = lib.makeLibraryPath deps.libraries;
in
pkgs.devshell.mkShell {
  name = "yambaru";
  packages =
    deps.buildTools
    ++ deps.testTools
    ++ [
      pkgs.rustc
      pkgs.rust-analyzer
      pkgs.cargo
      rustfmt
      pkgs.clippy
      pkgs.stdenv.cc
      pkgs.wayland-utils
      deps.libinput.bin
      pkgs.seatd.bin
      pkgs.libdrm.bin
      pkgs.vulkan-tools
      pkgs.vulkan-validation-layers
      pkgs.xwayland
      pkgs.pipewire
      pkgs.qemu
    ];

  env = [
    {
      name = "RUST_SRC_PATH";
      value = pkgs.rustPlatform.rustLibSrc;
    }
    {
      name = "YAMBARU_LABEL_ATLAS";
      value = "${deps.labelAtlas}";
    }
    {
      name = "YAMBARU_TEST_FONTS";
      value = "${deps.testFonts}";
    }
    {
      name = "YAMBARU_LAVAPIPE";
      value = deps.lavapipe;
    }
    {
      name = "PATH";
      prefix = "${deps.wlcs}/libexec/wlcs";
    }
    {
      name = "PKG_CONFIG_PATH";
      value = lib.makeSearchPath "lib/pkgconfig" headers + ":${pkgs.wayland-protocols}/share/pkgconfig";
    }
    {
      name = "C_INCLUDE_PATH";
      value = lib.makeSearchPath "include" headers;
    }
    {
      name = "LIBRARY_PATH";
      value = libraries;
    }
    {
      name = "LD_LIBRARY_PATH";
      value = libraries;
    }
    {
      name = "VK_ADD_DRIVER_FILES";
      prefix = deps.lavapipe;
    }
    {
      name = "VK_LAYER_PATH";
      prefix = deps.validation;
    }
    {
      name = "YAMBARU_VALIDATION";
      value = deps.validation;
    }
  ];
}
