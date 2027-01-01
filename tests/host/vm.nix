{
  pkgs,
  yambaru,
  native,
  trial ? false,
}:
let
  python = pkgs.python3.withPackages (p: [ p.evdev ]);
  trialScripts = pkgs.lib.fileset.toSource {
    root = ./.;
    fileset = pkgs.lib.fileset.unions [
      ./trial_guest.py
      ./guest.py
      ./smoke.py
    ];
  };
  check =
    if trial then
      pkgs.writeShellScriptBin "check-trial" ''
        export PYTHONPATH=${trialScripts}:${../vm}
        exec ${python}/bin/python -u ${trialScripts}/trial_guest.py --disposable-vm
      ''
    else
      pkgs.writeShellScriptBin "check-smoke" ''
        export PYTHONPATH=${../vm}
        exec ${python}/bin/python -u ${./guest.py} "$@"
      '';
  exercise =
    if trial then
      ''
        def exercise() -> None:
            machine.succeed("mountpoint -q /sys/kernel/debug || mount -t debugfs debugfs /sys/kernel/debug")
            print(machine.succeed("check-trial", timeout=timedelta(seconds=120)))
      ''
    else
      ''
        def operator(unit: str, flags: str, check: str, *, timeout: int = 180) -> None:
            login(unit, 4, "tty", f"${native}/bin/yambaru-native-smoke arm {flags}")
            # PAM moves the runner to a session scope. Check the listening
            # socket rather than matching the transient unit's journal.
            machine.wait_until_succeeds(
                "ss -xlH | grep -F /run/user/1000/yambaru-native-smoke.sock",
                timeout=timedelta(seconds=15),
            )
            print(machine.succeed(check, timeout=timedelta(seconds=timeout)))
            machine.wait_until_fails(f"systemctl is-active {unit}", timeout=timedelta(seconds=10))

        def exercise() -> None:
            operator("operator", "--require-pad --vkms", "check-smoke", timeout=270)
            operator("display-only", "--vkms", "check-smoke --display-only")
            operator("desktop-operator", "--desktop --require-pad --vkms", "check-smoke --desktop")
            operator("cadence", "--cadence --scale 1.7 --vkms", "check-smoke --cadence")
      '';
in
pkgs.testers.runNixOSTest {
  name = if trial then "yambaru-native-trial" else "yambaru-native-smoke";
  nodes.machine = {
    boot.kernelModules = [ "vkms" ];
    hardware.uinput.enable = true;
    hardware.graphics.enable = trial;
    services.udev.extraRules = ''
      SUBSYSTEM=="input", KERNEL=="event*", ATTRS{name}=="Yambaru Touchpad", ENV{ID_INTEGRATION}="internal"
    ''
    # The trial must be able to lose its last full keyboard. Keep the
    # emulated consoles available to Linux, but out of the libinput seat.
    + pkgs.lib.optionalString trial ''
      SUBSYSTEM=="input", KERNEL=="event*", ENV{ID_INPUT_KEYBOARD}=="1", ATTRS{name}!="Yambaru Keyboard", ENV{LIBINPUT_IGNORE_DEVICE}="1"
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
      native
      yambaru
      pkgs.wayland-utils
      check
    ]
    ++ pkgs.lib.optional trial pkgs.wpaperd;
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

    ${exercise}

    machine.wait_for_unit("multi-user.target")
    try:
        login("desktop", 7, "wayland", "${yambaru}/bin/yambaru --headless --socket yambaru-0")
        machine.wait_for_file("/run/user/1000/yambaru-0", timeout=timedelta(seconds=15))
        machine.succeed('loginctl activate "$(loginctl show-user pilot -p Display --value)"')
        exercise()
    finally:
        print(machine.execute("journalctl --no-pager _UID=1000 + _SYSTEMD_UNIT=systemd-logind.service")[1])
  '';
}
