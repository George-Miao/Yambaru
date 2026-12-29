use std::fs;

use super::*;

#[test]
fn picker_opt_in_is_independent_of_reload_and_can_be_overridden() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let base = dir.path().join("base.toml");
    let include = "version=1\ninclude=['base.toml']\ndesktop.ipc_reload=true";
    fs::write(&path, include).unwrap();
    fs::write(&base, "version=1").unwrap();
    assert!(!check(&path).unwrap().ipc_pick);

    fs::write(&base, "version=1\ndesktop.ipc_pick=true").unwrap();
    assert!(check(&path).unwrap().ipc_pick);
    assert!(prepare(&path, Policy::DesktopReload).unwrap().ipc_pick);

    fs::write(&path, format!("{include}\ndesktop.ipc_pick=false")).unwrap();
    for policy in [Policy::DesktopLogin, Policy::DesktopReload] {
        let profile = prepare(&path, policy).unwrap();
        assert!(!profile.ipc_pick);
        assert!(profile.ipc_reload);
    }
}

#[test]
fn picker_requires_a_desktop_boolean() {
    let error = parse(b"version=1\ndesktop.ipc_pick=true", Policy::Native)
        .err()
        .unwrap();
    assert!(error.to_string().contains("requires --desktop"), "{error}");
    for setting in [
        "ipc_pick=true",
        "desktop.ipc_pick='true'",
        "desktop.ipc_pick=1",
    ] {
        let text = format!("version=1\n{setting}");
        for policy in [Policy::DesktopLogin, Policy::DesktopReload] {
            assert!(
                parse(text.as_bytes(), policy).is_err(),
                "accepted {setting}"
            );
        }
    }
}
