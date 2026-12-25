{
  pkgs,
  yambaru,
  native-smoke,
}:
let
  python = pkgs.python3.withPackages (p: [ p.evdev ]);
  check = pkgs.writeShellScriptBin "check-smoke" ''
    export PYTHONPATH=${../vm}
    exec ${python}/bin/python -u ${./guest.py} "$@"
  '';
in
pkgs.testers.runNixOSTest {
  name = "yambaru-native-smoke";
  nodes.machine = {
    boot.kernelModules = [ "vkms" ];
    hardware.uinput.enable = true;
    services.udev.extraRules = ''
      SUBSYSTEM=="input", KERNEL=="event*", ATTRS{name}=="Yambaru Touchpad", ENV{ID_INTEGRATION}="internal"
    '';
    users.users.pilot = {
      isNormalUser = true;
      uid = 1000;
    };
    # Use logind's stock chvt policy for active and inactive local users.
    security.polkit.enable = true;
    # Keep getty from claiming either of the two PAM logins on activation.
    services.logind.settings.Login = {
      NAutoVTs = 0;
      ReserveVT = 0;
    };
    virtualisation.cores = 2;
    environment.systemPackages = [
      native-smoke
      yambaru
      pkgs.wayland-utils
      check
    ];
  };

  testScript = ''
    from datetime import timedelta

    def login(unit: str, tty: int, kind: str, command: str) -> None:
        machine.succeed(
            f"systemd-run --unit={unit} --collect --service-type=exec --uid=pilot "
            f"-p PAMName=login --setenv=XDG_SESSION_TYPE={kind} -p NoNewPrivileges=yes "
            f"-p TTYPath=/dev/tty{tty} -p TTYReset=yes -p StandardInput=tty "
            f"-p StandardOutput=journal -p StandardError=journal -p TimeoutStartSec=10s {command}"
        )

    def operator(unit: str, *, require_pad: bool) -> None:
        arm = "${native-smoke}/bin/yambaru-native-smoke arm"
        login(unit, 4, "tty", arm + (" --require-pad --vkms" if require_pad else " --vkms"))
        # PAM moves the runner to a session scope. Check the listening
        # socket rather than matching the transient unit's journal.
        machine.wait_until_succeeds(
            "ss -xlH | grep -F /run/user/1000/yambaru-native-smoke.sock",
            timeout=timedelta(seconds=15),
        )
        check = "check-smoke" if require_pad else "check-smoke --display-only"
        print(machine.succeed(check, timeout=timedelta(seconds=150)))
        machine.wait_until_fails(f"systemctl is-active {unit}", timeout=timedelta(seconds=10))

    machine.wait_for_unit("multi-user.target")
    try:
        login("desktop", 7, "wayland", "${yambaru}/bin/yambaru --headless --socket yambaru-0")
        machine.wait_for_file("/run/user/1000/yambaru-0", timeout=timedelta(seconds=15))
        machine.succeed('loginctl activate "$(loginctl show-user pilot -p Display --value)"')
        operator("operator", require_pad=True)
        operator("display-only", require_pad=False)
    finally:
        print(machine.execute("journalctl --no-pager _UID=1000 + _SYSTEMD_UNIT=systemd-logind.service")[1])
  '';
}
