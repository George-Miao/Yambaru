use std::fs;

use super::*;

#[test]
fn picker_opt_in_is_independent_of_reload_and_can_be_overridden() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let base = dir.path().join("base.toml");
    let include = "version=1\ninclude=['base.toml']\ndesktop.ipc_reload=true";
    fs::write(&path, include).unwrap();
    for (settings, window, color) in [
        ("", false, false),
        ("ipc_pick=true", true, false),
        ("ipc_pick_color=true", false, true),
    ] {
        fs::write(&base, format!("version=1\n[desktop]\n{settings}")).unwrap();
        let profile = check(&path).unwrap();
        assert_eq!(profile.ipc_pick, window);
        assert_eq!(profile.ipc_pick_color, color);
    }

    fs::write(
        &base,
        "version=1\n[desktop]\nipc_pick=true\nipc_pick_color=true",
    )
    .unwrap();
    for (key, window, color) in [("ipc_pick", false, true), ("ipc_pick_color", true, false)] {
        fs::write(&path, format!("{include}\ndesktop.{key}=false")).unwrap();
        for policy in [Policy::DesktopLogin, Policy::DesktopReload] {
            let profile = prepare(&path, policy).unwrap();
            assert_eq!(profile.ipc_pick, window);
            assert_eq!(profile.ipc_pick_color, color);
            assert!(profile.ipc_reload);
        }
    }
}

#[test]
fn picker_requires_a_desktop_boolean() {
    for key in ["ipc_pick", "ipc_pick_color"] {
        let text = format!("version=1\ndesktop.{key}=true");
        let error = parse(text.as_bytes(), Policy::Native).err().unwrap();
        assert!(error.to_string().contains("requires --desktop"), "{error}");
    }
    for setting in [
        "ipc_pick=true",
        "desktop.ipc_pick='true'",
        "desktop.ipc_pick=1",
        "ipc_pick_color=true",
        "desktop.ipc_pick_color='true'",
        "desktop.ipc_pick_color=1",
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
