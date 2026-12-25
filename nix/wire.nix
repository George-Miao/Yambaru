{
  pkgs,
  deps,
  runner,
}:
let
  run = pkgs.writeShellScript "yambaru-wire" ''
    set -eu
    export YAMBARU_RENDER_KVM=1
    export YAMBARU_RENDER_VGEM=/dev/yambaru-vgem
    export YAMBARU_RENDER_TIMELINE=/dev/yambaru-timeline
    export YAMBARU_LAVAPIPE=${deps.lavapipe}
    export YAMBARU_VALIDATION=${deps.validation}
    export VK_DRIVER_FILES="$YAMBARU_LAVAPIPE"
    export VK_LAYER_PATH="$YAMBARU_VALIDATION"
    export VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation
    export VK_LAYER_VALIDATE_SYNC=1
    export VK_LOADER_DEBUG=layer
    test -c /dev/udmabuf
    test -c "$YAMBARU_RENDER_VGEM"
    test -c "$YAMBARU_RENDER_TIMELINE"
    exec ${runner}
  '';
in
pkgs.testers.runNixOSTest {
  name = "yambaru-wire";
  nodes.machine = {
    system.extraDependencies = [ run ];
    virtualisation.memorySize = 2048;
    virtualisation.cores = 2;
    users.users.renderer.isNormalUser = true;
    # VGEM shares the client's DMA-BUF reservation. No primary node or
    # privileged access to debugfs is needed to create the delayed writer.
    # VirtIO provides independent DRM timelines, not the Vulkan device.
    virtualisation.qemu.options = [ "-device virtio-gpu-pci" ];
    boot.kernelModules = [
      "vgem"
      "virtio_gpu"
    ];
    services.udev.extraRules = ''
      KERNEL=="udmabuf", OWNER="renderer", MODE="0600"
      SUBSYSTEM=="drm", KERNEL=="renderD*", KERNELS=="vgem", OWNER="renderer", MODE="0600", SYMLINK+="yambaru-vgem"
      SUBSYSTEM=="drm", KERNEL=="renderD*", ATTRS{vendor}=="0x1af4", ATTRS{device}=="0x1050", OWNER="renderer", MODE="0600", SYMLINK+="yambaru-timeline"
    '';
  };
  testScript = ''
    from datetime import timedelta
    machine.wait_for_unit("multi-user.target")
    machine.succeed("udevadm settle")
    print(machine.succeed("su - renderer -c ${run}", timeout=timedelta(seconds=90)))
  '';
}
