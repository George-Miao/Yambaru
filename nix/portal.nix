{ pkgs }:
let
  # The shortcut backend only handles named actions. It has no display or
  # capture socket and does not link the graphics or media stack.
  shortcuts =
    pkgs.runCommandCC "yambaru-portal-shortcuts"
      {
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [ pkgs.systemdLibs ];
      }
      ''
        mkdir -p "$out/libexec"
        $CC -std=c11 -Wall -Wextra -Werror ${./portal-shortcuts.c} \
          $(pkg-config --cflags --libs libsystemd) -o "$out/libexec/yambaru-portal-shortcuts"
      '';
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
  # Only the compositor launches these backends with private connections.
  # Publish discovery metadata, never a D-Bus activation file or a unit.
  postInstall = ''
    mv "$out/libexec/xdg-desktop-portal-wlr" "$out/libexec/yambaru-portal"
    ln -s ${shortcuts}/libexec/yambaru-portal-shortcuts "$out/libexec/"
    rm "$out/share/dbus-1/services/org.freedesktop.impl.portal.desktop.wlr.service"
    portals="$out/share/xdg-desktop-portal/portals"
    rm "$portals/wlr.portal"
    cat > "$portals/yambaru.portal" <<'EOF'
    [portal]
    DBusName=org.freedesktop.impl.portal.desktop.yambaru
    Interfaces=org.freedesktop.impl.portal.ScreenCast;
    UseIn=yambaru;
    EOF
    cat > "$portals/yambaru-shortcuts.portal" <<'EOF'
    [portal]
    DBusName=org.freedesktop.impl.portal.desktop.yambaru.shortcuts
    Interfaces=org.freedesktop.impl.portal.GlobalShortcuts;
    UseIn=yambaru;
    EOF
  '';
  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/libexec/yambaru-portal"
    test -x "$out/libexec/yambaru-portal-shortcuts"
    test -z "$(find "$out" -name '*.service' -print -quit)"
    test ! -d "$out/lib/systemd/user"
    test ! -d "$out/share/systemd/user"
    portals="$out/share/xdg-desktop-portal/portals"
    test "$(find "$out" -name '*.portal' | wc -l)" = 2
    metadata="$portals/yambaru-shortcuts.portal"
    grep -Fxq 'DBusName=org.freedesktop.impl.portal.desktop.yambaru.shortcuts' "$metadata"
    test "$(grep '^Interfaces=' "$metadata")" = 'Interfaces=org.freedesktop.impl.portal.GlobalShortcuts;'
    metadata="$portals/yambaru.portal"
    grep -Fxq 'DBusName=org.freedesktop.impl.portal.desktop.yambaru' "$metadata"
    test "$(grep '^Interfaces=' "$metadata")" = 'Interfaces=org.freedesktop.impl.portal.ScreenCast;'
    runHook postInstallCheck
  '';
})
