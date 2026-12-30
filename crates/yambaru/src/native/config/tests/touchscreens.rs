use std::fs;

use super::*;

#[test]
fn mappings_merge_by_selector_in_basic_and_desktop_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(
        dir.path().join("base.toml"),
        r#"
        version = 1
        [touchscreens."USB Touch Panel"]
        output = "DP-1"
        [touchscreens."pci-0000:00:14.0-usb-0:2:1.0"]
        output = "DP-2"
        "#,
    )
    .unwrap();
    fs::write(
        &path,
        r#"
        version = 1
        include = ["base.toml"]
        [touchscreens."USB Touch Panel"]
        output = "Virtual-1"
        "#,
    )
    .unwrap();
    for policy in [Policy::Native, Policy::DesktopLogin, Policy::DesktopReload] {
        let mappings = prepare(&path, policy).unwrap().pads.touchscreens;
        assert_eq!(mappings["USB Touch Panel"], "Virtual-1");
        assert_eq!(mappings["pci-0000:00:14.0-usb-0:2:1.0"], "DP-2");
    }
}

#[test]
fn malformed_mapping_rejects_the_whole_profile() {
    for entry in [
        "''.output = 'DP-1'",
        "'  '.output = 'DP-1'",
        "Panel = {}",
        "Panel = ['DP-1']",
        "Panel.output = 1",
        "Panel.output = ''",
        "Panel.output = ' DP-1'",
        "Panel.output = 'DP-1 '",
        "Panel = { output = 'DP-1', connector = 'DP-2' }",
    ] {
        let text = format!("version = 1\n[touchscreens]\nOther.output = 'Virtual-1'\n{entry}");
        for policy in [Policy::Native, Policy::DesktopLogin, Policy::DesktopReload] {
            assert!(parse(text.as_bytes(), policy).is_err(), "accepted {entry}");
        }
    }
}
