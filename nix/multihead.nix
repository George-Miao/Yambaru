{
  pkgs,
  deps,
  suite,
}:
let
  runtime = "/run/dual-render";
  dual = import ./dual-vkms.nix { inherit pkgs; };
  run = pkgs.writeShellScript "dual-render" ''
    set -eu
    export LIBSEAT_BACKEND=logind
    export XDG_RUNTIME_DIR=${runtime} WAYLAND_DISPLAY=yambaru-0
    export YAMBARU_RENDER_KVM=1 YAMBARU_RENDER_VKMS=1
    export YAMBARU_RENDER_VGEM=/dev/yambaru-vgem
    export YAMBARU_LAVAPIPE=${deps.lavapipe}
    export YAMBARU_VALIDATION=${deps.validation}
    export VK_DRIVER_FILES="$YAMBARU_LAVAPIPE" VK_LAYER_PATH="$YAMBARU_VALIDATION"
    export VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation
    export VK_LAYER_VALIDATE_SYNC=1 VK_LOADER_DEBUG=layer
    exec > "$XDG_RUNTIME_DIR/results" 2>&1
    publish() {
      echo "$2" > "$XDG_RUNTIME_DIR/$1.tmp"
      mv "$XDG_RUNTIME_DIR/$1.tmp" "$XDG_RUNTIME_DIR/$1"
    }
    publish session "$XDG_SESSION_ID"
    read -r start < /run/start-render
    test -c /dev/udmabuf
    test -c "$YAMBARU_RENDER_VGEM"
    rc=0
    ${suite} --ignored --exact dual_vkms --nocapture --test-threads=1 || rc=$?
    publish exit "$rc"
    # Keep the real seat active until the VM has collected the result.
    read -r stop < /run/start-render
  '';
in
pkgs.testers.runNixOSTest {
  name = "yambaru-multihead";
  nodes.machine = {
    imports = [ dual.module ];
    boot.kernelModules = [ "vgem" ];
    # Leave the second CRTC idle instead of attaching a kernel console to it.
    boot.kernelParams = [ "drm_client_lib.active=" ];
    environment.systemPackages = [ pkgs.kbd ];
    services.udev.extraRules = ''
      KERNEL=="udmabuf", OWNER="renderer", MODE="0600"
      SUBSYSTEM=="drm", KERNEL=="renderD*", KERNELS=="vgem", OWNER="renderer", MODE="0600", SYMLINK+="yambaru-vgem"
    '';
    virtualisation.cores = 2;
    virtualisation.memorySize = 2048;
    users.users.renderer.isNormalUser = true;
    services.getty.autologinUser = "renderer";
    systemd.tmpfiles.rules = [
      "p /run/start-render 0644 root root -"
      "p /run/primary-observed 0644 root root -"
      "d ${runtime} 0700 renderer users -"
    ];
    programs.bash.loginShellInit = ''
      if [ "$(tty)" = /dev/tty1 ] && [ "$USER" = renderer ]; then
        exec ${run}
      fi
    '';
  };
  testScript = ''
    from datetime import timedelta

    root = "${runtime}"
    limit = timedelta(seconds=45)
    heads = "/sys/bus/faux/devices/dual/drm/card*/card*-Virtual-*/status"
    connector = "/sys/kernel/config/vkms/dual/connectors/v2/status"
    source = "/sys/kernel/config/vkms/dual/connectors/v1/status"

    def expect_heads(connected: int) -> None:
        print(machine.succeed(f"grep -H . {heads}"))
        machine.succeed(f"test $(grep -hx connected {heads} | wc -l) -eq {connected}")
        machine.succeed(f"test $(grep -hx disconnected {heads} | wc -l) -eq {2 - connected}")

    def wait_for(marker: str) -> None:
        machine.wait_until_succeeds(f"test -f {root}/{marker} || test -f {root}/exit", timeout=limit)
        machine.succeed(f"test -f {root}/{marker}")

    def checksums(marker: str, skip: int = -1) -> list[str]:
        wait_for(marker)
        # Only the guest driver opens CRC debugfs. Each control switch and
        # sample is on this test's configfs device, never another card.
        values = machine.succeed("skip=" + str(skip) + """
            set -euo pipefail
            card=$(basename /sys/bus/faux/devices/dual/drm/card[0-9]*)
            index=-1
            for crc in /sys/kernel/debug/dri/''${card#card}/*/crc; do
                index=$((index + 1))
                # An unplugged CRTC no longer produces CRC events.
                if [ "$index" = "$skip" ]; then continue; fi
                echo auto > "$crc/control"
                # Closing data stops CRC collection. VKMS accepts "auto" as
                # the source, not "none"; the stream is not seekable.
                timeout 8 awk 'NR == 4 {print $2; exit}' "$crc/data"
            done
        """, timeout=limit).splitlines()
        assert len(values) == (1 if skip >= 0 else 2)
        assert all(int(value, 16) >= 0 for value in values)
        machine.succeed("echo 1 > /run/primary-observed", timeout=limit)
        return values

    def mirror(backend: str, desktop: int, dark: str) -> None:
        # Each encoder has one possible CRTC. Identify the first connector
        # by its observed primary flips, never by DRM object numbering.
        def pair(marker: str) -> tuple[str, str]:
            values = checksums(f"{backend}-{marker}")
            return values[desktop], values[1 - desktop]

        cursor, clean = pair("cursor")
        local, copy = pair("public")
        assert dark not in (local, copy)
        assert cursor != local and clean == copy
        warm, unchanged = pair("warm-source")
        assert warm != local and unchanged == copy
        original, tinted = pair("warm-sink")
        assert original == local and tinted not in (copy, dark)
        original, profiled = pair("calibrated")
        assert original == local and profiled not in (copy, tinted, dark)
        assert pair("neutral") == (local, copy)

        original, masked = pair("local")
        assert original == local and masked not in (copy, dark)
        notes, protected = pair("notes")
        assert notes != local and protected == masked
        slides, shared = pair("slides")
        assert slides != notes and shared not in (masked, dark)
        assert pair("global") == (slides, shared)
        private, protected = pair("global-notes")
        assert private != slides and protected == shared
        original, restored = pair("restored")
        assert original == private and restored not in (shared, dark)

        machine.succeed(f"echo 2 > {source}; udevadm settle")
        expect_heads(1)
        assert checksums(f"{backend}-offline", skip=desktop) == [dark]
        machine.succeed(f"echo 1 > {source}; udevadm settle")
        expect_heads(2)
        recovered, resumed = pair("recovered")
        assert dark not in (recovered, resumed)
        updated, mirrored = pair("updated")
        assert updated != recovered and mirrored not in (dark, resumed)
        assert pair("locked") == (dark, dark)
        machine.succeed(f"echo 2 > {source}; udevadm settle")
        expect_heads(1)
        assert checksums(f"{backend}-mirror-only", skip=desktop) == [dark]
        machine.succeed(f"echo 1 > {source}; udevadm settle")
        expect_heads(2)
        print(f"VKMS mirror: {backend} CRCs isolated both transforms and masks; black on unplug and lock")

    machine.wait_for_unit("multi-user.target")
    machine.wait_for_file(f"{root}/session", timeout=limit)
    machine.succeed(f'test "$(loginctl show-seat seat0 -p ActiveSession --value)" = "$(cat {root}/session)"')
    machine.succeed("${dual.topology}")
    # Without fbdev nothing has called fill_modes yet. Probe the configured
    # connectors, without forcing either connection state or enabling a CRTC.
    machine.succeed(f'for output in {heads}; do echo detect > "$output"; done; udevadm settle')
    expect_heads(2)
    machine.succeed("echo start > /run/start-render", timeout=limit)
    try:
        # VKMS has no non-desktop property control. Only the test binary
        # designates v2. The kernel grants and revokes an actual DRM lease.
        for event, status, count in [("unplug", 2, 1), ("replug", 1, 2)]:
            wait_for(f"lease-{event}")
            machine.succeed(f"echo {status} > {connector}; udevadm settle")
            expect_heads(count)
            machine.succeed("echo 1 > /run/primary-observed", timeout=limit)
        for event, tty in [("switch-away", 2), ("return", 1)]:
            wait_for(f"lease-{event}")
            machine.succeed(f"chvt {tty}", timeout=limit)
            machine.wait_until_succeeds(
                f'test "$(cat /sys/class/tty/tty0/active)" = tty{tty}', timeout=limit
            )
            if tty == 1:
                machine.wait_until_succeeds(
                    f'test "$(loginctl show-seat seat0 -p ActiveSession --value)" = "$(cat {root}/session)"',
                    timeout=limit,
                )
            machine.succeed("echo 1 > /run/primary-observed", timeout=limit)
        wait_for("client-ready")
        machine.succeed(f"echo 2 > {connector}; udevadm settle")
        expect_heads(1)
        wait_for("client-survived")
        machine.succeed(f"echo 1 > {connector}; udevadm settle")
        expect_heads(2)
        white = checksums("white-composed")
        assert checksums("before-acquire") == white
        assert checksums("white-primary") == white
        black = checksums("black-primary")
        assert checksums("black-composed") == black
        changed, = (i for i, (a, b) in enumerate(zip(white, black)) if a != b)
        assert checksums("white-captured") == white
        assert checksums("copy-before-acquire") == black
        assert checksums("offset-composed") == white
        gray = checksums("gray-composed")
        direct = checksums("gray-primary")
        calibrated = checksums("gray-calibrated")
        for sample in (gray, direct, calibrated):
            assert sample[1 - changed] == white[1 - changed]
            assert sample[changed] not in (white[changed], black[changed])
        assert calibrated[changed] not in (gray[changed], direct[changed])
        assert checksums("gray-restored") == gray
        assert checksums("gray-eligible") == direct
        assert checksums("gray-handoff") == calibrated
        print("VKMS primary: ICC changed only the primary midtones; neutral scanout restored")
        assert checksums("neutral-primary") == white
        assert checksums("private-composed") == white
        assert checksums("renamed-composed") == white
        assert checksums("disabled-composed") == white
        assert checksums("signal-composed") == white
        print("VKMS primary: composed and direct CRCs match; peer unchanged")
        covered = checksums("primary-covered")
        assert covered == [black[changed], black[changed]]
        for backend in ("Lavapipe", "Pixman"):
            mirror(backend, changed, black[changed])
        wait_for("primary-unplug")
        machine.succeed(f"echo 2 > {source}; udevadm settle")
        expect_heads(1)
        wait_for("exit")
        machine.succeed(f"grep -qx 0 {root}/exit")
    finally:
        output = machine.succeed(f"cat {root}/results")
        print(output)
    assert 'Inserted device layer "VK_LAYER_KHRONOS_validation"' in output
    for diagnostic in ("VUID-", "Validation Error", "SYNC-HAZARD", "ERROR: [Loader"):
        assert diagnostic not in output, diagnostic
    preferred = machine.succeed("readlink -f /dev/yambaru-vgem").strip()
    assert f"Vulkan unavailable for {preferred}:" in output and "using display defaults" in output
    assert "VKMS copy: VGEM acquire, modifier refusal, Lavapipe copy and release verified" in output
    assert "VKMS lease: destruction, disconnect, unplug, VT recovery and lock revoked scanout" in output
    assert "dual VKMS: two heads, survivor and replacement presented" in output
    assert "dual VKMS: HDR and auto fell back to SDR (Edid) through replug" in output
    assert "VKMS primary: acquire, replacement, capture, cursor, fit, color, privacy, disable and lock verified" in output
    assert "VKMS primary: async hint preserved synchronized direct scanout and composition fallback" in output
    assert "VKMS primary: unplug released the active plane and preserved its peer" in output
    assert "VKMS signal: pending primary retired before verified SDR fallback" in output
    for backend in ("Lavapipe", "Pixman"):
        assert f"VKMS mirror: {backend} confirmed single desktop, isolated color and privacy, replug and lock" in output
    assert "test result: ok. 1 passed; 0 failed; 0 ignored" in output
  '';
}
