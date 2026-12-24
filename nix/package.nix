{ pkgs, deps }:
let
  inherit (pkgs) lib;
  manifest = builtins.fromTOML (builtins.readFile ../crates/yambaru/Cargo.toml);
  flags = [
    "--locked"
    "--package"
    "yambaru"
  ];
in
pkgs.rustPlatform.buildRustPackage {
  pname = "yambaru";
  inherit (manifest.package) version;
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../crates
      ../tests/harness
      ../tests/traces
      ../xtask
    ];
  };
  cargoLock.lockFile = ../Cargo.lock;
  cargoBuildFlags = flags;
  cargoTestFlags = flags;
  nativeBuildInputs = deps.buildTools;
  buildInputs = deps.libraries;

  # Exercise the installed ELF's own search path, not the devshell's.
  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    env -u LD_LIBRARY_PATH VK_DRIVER_FILES=${deps.lavapipe} "$out/bin/yambaru" --probe > probe.log
    cat probe.log
    grep -Fq 'libinput.path=${lib.getLib deps.libinput}/lib/libinput.so' probe.log
    runHook postInstallCheck
  '';

  meta.mainProgram = "yambaru";
}
