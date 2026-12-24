use std::process::Command;

#[test]
fn no_display_or_vulkan_driver_is_not_an_unsupported_capability() {
    let output = Command::new(env!("CARGO_BIN_EXE_yambaru"))
        .arg("--probe")
        .env_clear()
        .env("WAYLAND_DISPLAY", "/dev/null/wayland-0")
        .env("VK_DRIVER_FILES", "/dev/null/missing-icd.json")
        .output()
        .unwrap();
    let report = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        report.contains("wayland.color_protocols=pending"),
        "{report}"
    );
    assert!(
        report.contains("vulkan.dmabuf_import+fences=pending"),
        "{report}"
    );
    assert!(!report.contains("wayland.host.wp_color_manager_v1=unsupported"));
    assert!(!report.contains("vulkan.sync_fd_fence.import=unsupported"));
}
