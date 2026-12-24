{
  pkgs,
  libinput,
  yambaru,
}:
let
  checkInput = pkgs.writers.writePython3Bin "check-input" {
    libraries = [ pkgs.python3Packages.evdev ];
  } ./devices.py;
in
pkgs.testers.runNixOSTest {
  name = "yambaru-vm";

  nodes.machine = {
    boot.kernelModules = [ "vkms" ];
    hardware.uinput.enable = true;

    environment.systemPackages = [
      yambaru
      libinput.bin
      pkgs.libdrm.bin
      checkInput
    ];

    # Leave device classification to udev's input_id builtin.
    services.udev.extraRules = ''
      SUBSYSTEM=="input", KERNEL=="event*", ATTRS{name}=="Yambaru Touchpad", ENV{ID_INTEGRATION}="internal"
    '';
  };

  testScript = ''
    machine.wait_for_unit("multi-user.target")
    connectors = machine.succeed("modetest -M vkms -c")
    assert "connected" in connectors.split(), connectors
    print(machine.succeed("check-input", timeout=30))
  '';
}
