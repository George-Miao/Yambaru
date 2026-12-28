{ pkgs, yambaru }:
let
  launcher = pkgs.writeShellScript "yambaru-session" ''
    set -eu
    if (( EUID == 0 || $# != 0 )); then
      echo 'yambaru-session: run as a regular user without arguments' >&2
      exit 1
    fi
    if [[ ''${XDG_RUNTIME_DIR:-} != /* ]]; then
      echo 'yambaru-session: expected an absolute XDG_RUNTIME_DIR' >&2
      exit 1
    fi

    unset DISPLAY WAYLAND_DISPLAY WAYLAND_SOCKET WAYLAND_DEBUG XAUTHORITY
    unset DESKTOP_STARTUP_ID XDG_ACTIVATION_TOKEN
    export XDG_SESSION_TYPE=wayland XDG_CURRENT_DESKTOP=Yambaru
    export XDG_SESSION_DESKTOP=yambaru DESKTOP_SESSION=yambaru

    # XDG paths must be absolute. Never search the login directory or /.config.
    base=
    if [[ ''${XDG_CONFIG_HOME:-} == /* ]]; then
      base=$XDG_CONFIG_HOME
    elif [[ ''${HOME:-} == /* ]]; then
      base=$HOME/.config
    fi
    if [[ -n $base ]]; then
      dir=$base/yambaru
      file=$dir/config.toml
      if [[ -e $file || -L $file ]]; then
        if [[ ! -f $file || ! -r $file ]]; then
          echo "yambaru-session: expected a readable regular file: $file" >&2
          exit 1
        fi
        set -- --config "$file"
      else
        # A failed existence check can also mean a broken or inaccessible parent.
        while [[ -n $dir && ! -e $dir && ! -L $dir ]]; do
          dir=''${dir%/*}
        done
        if [[ -n $dir && ( ! -d $dir || ! -x $dir ) ]]; then
          echo "yambaru-session: cannot access $dir" >&2
          exit 1
        fi
      fi
    fi
    exec ${yambaru}/bin/yambaru --native --desktop "$@"
  '';
in
pkgs.runCommand "yambaru-session"
  {
    passthru.providedSessions = [ "yambaru" ];
    meta.mainProgram = "yambaru-session";
  }
  ''
    install -Dm755 ${launcher} "$out/bin/yambaru-session"
    mkdir -p "$out/share/wayland-sessions"
    cat > "$out/share/wayland-sessions/yambaru.desktop" <<EOF
    [Desktop Entry]
    Name=Yambaru
    Comment=Wayland desktop (SDR)
    Type=Application
    Exec=$out/bin/yambaru-session
    TryExec=$out/bin/yambaru-session
    DesktopNames=Yambaru;
    EOF
  ''
