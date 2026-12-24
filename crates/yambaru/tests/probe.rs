use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Duration;

fn probe() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_yambaru"));
    command
        .arg("--probe")
        .env_clear()
        .env("WAYLAND_DISPLAY", "/dev/null/wayland-0")
        .env("VK_DRIVER_FILES", "/dev/null/missing-icd.json");
    command
}

#[test]
fn no_display_or_vulkan_driver_is_not_an_unsupported_capability() {
    let output = probe().output().unwrap();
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

#[test]
fn kms_requires_an_explicit_open_descriptor() {
    let output = probe().output().unwrap();
    let report = String::from_utf8(output.stdout).unwrap();
    assert!(
        report.contains("kms.properties=pending reason=pass --kms-stdin"),
        "{report}"
    );
    assert!(!report.contains("kms.driver="));

    let output = probe()
        .arg("--kms-stdin")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success());
    let report = String::from_utf8(output.stdout).unwrap();
    assert!(
        report.contains("kms.properties=pending reason=stdin:"),
        "{report}"
    );
    assert!(!report.contains("kms.driver="));
}

#[test]
fn stalled_wayland_peer_does_not_block_other_probes() {
    let (mut server, client) = UnixStream::pair().unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let child = probe()
        .env("WAYLAND_SOCKET", "0")
        .stdin(OwnedFd::from(client))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // The probe must send its requests and close the socket without a reply.
    let mut requests = Vec::new();
    server.read_to_end(&mut requests).unwrap();
    assert!(!requests.is_empty());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let report = String::from_utf8(output.stdout).unwrap();
    assert!(
        report.contains("wayland.color_protocols=pending reason=registry timeout"),
        "{report}"
    );
    assert!(
        report.contains("vulkan.dmabuf_import+fences=pending"),
        "{report}"
    );
    assert!(report.contains("kms.properties=pending"), "{report}");
}
