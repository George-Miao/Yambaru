{ pkgs }:
let
  # A native executable, not a shell command or an application found on PATH.
  chooser =
    pkgs.runCommandCC "yambaru-portal-chooser"
      {
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [ pkgs.gtk3 ];
      }
      ''
        mkdir -p "$out/libexec"
        $CC -std=c11 -Wall -Wextra -Werror ${./portal-chooser.c} \
          $(pkg-config --cflags --libs gtk+-3.0) -o "$out/libexec/yambaru-portal-chooser"
      '';
in
assert pkgs.xdg-desktop-portal-wlr.version == "0.9.0";
pkgs.xdg-desktop-portal-wlr.overrideAttrs (old: {
  pname = "yambaru-portal";
  patches = (old.patches or [ ]) ++ [ ./patches/yambaru-portal.patch ];
  postPatch = (old.postPatch or "") + ''
    substituteInPlace src/core/request.c \
      --replace-fail '@chooser@' '${chooser}/libexec/yambaru-portal-chooser'
  '';
  mesonFlags = old.mesonFlags ++ [
    "-Dsystemd=disabled"
    "-Dman-pages=disabled"
  ];
  # Only the compositor launches the backend with a private Wayland socket.
  # Publish discovery metadata, never a D-Bus activation file or a unit.
  postInstall = ''
    mv "$out/libexec/xdg-desktop-portal-wlr" "$out/libexec/yambaru-portal"
    rm "$out/share/dbus-1/services/org.freedesktop.impl.portal.desktop.wlr.service"
    portals="$out/share/xdg-desktop-portal/portals"
    rm "$portals/wlr.portal"
    cat > "$portals/yambaru.portal" <<'EOF'
    [portal]
    DBusName=org.freedesktop.impl.portal.desktop.yambaru
    Interfaces=org.freedesktop.impl.portal.ScreenCast;
    UseIn=yambaru;
    EOF
  '';
  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/libexec/yambaru-portal"
    test -z "$(find "$out" -name '*.service' -print -quit)"
    test ! -d "$out/lib/systemd/user"
    test ! -d "$out/share/systemd/user"
    metadata="$out/share/xdg-desktop-portal/portals/yambaru.portal"
    test "$(find "$out" -name '*.portal')" = "$metadata"
    grep -Fxq 'DBusName=org.freedesktop.impl.portal.desktop.yambaru' "$metadata"
    test "$(grep '^Interfaces=' "$metadata")" = 'Interfaces=org.freedesktop.impl.portal.ScreenCast;'
    runHook postInstallCheck
  '';
})
