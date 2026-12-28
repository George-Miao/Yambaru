use std::fs;

use super::*;

#[test]
fn xwayland_is_a_desktop_only_boolean() {
    let text = "version=1\n[desktop]\nxwayland=";
    for value in ["true", "false"] {
        let input = format!("{text}{value}");
        let error = parse(input.as_bytes(), Policy::Native).err().unwrap();
        assert!(
            error.to_string().contains("[desktop] requires --desktop"),
            "{error}"
        );
    }
    for value in ["1", "0", "'true'", "['app']", "{ enabled=true }"] {
        let input = format!("{text}{value}");
        assert!(
            parse(input.as_bytes(), Policy::DesktopLogin).is_err(),
            "accepted {value}"
        );
    }
    for input in ["version=1", "version=1\n[desktop]\nautostart=[['app']]"] {
        assert!(
            !parse(input.as_bytes(), Policy::DesktopLogin)
                .unwrap()
                .xwayland
        );
    }
}

#[test]
fn reload_exposes_the_merged_request_for_the_daemons_restart_check() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("config.toml");
    let layer = dir.path().join("apps.toml");
    let base = "version=1\ninclude=['apps.toml']";
    fs::write(&layer, "version=1\ndesktop.xwayland=true").unwrap();
    fs::write(&root, base).unwrap();
    let login = prepare(&root, Policy::DesktopLogin).unwrap();
    assert!(login.xwayland);
    assert!(prepare(&root, Policy::DesktopReload).unwrap().xwayland);
    fs::write(&root, format!("{base}\ndesktop.xwayland=false")).unwrap();
    assert!(!prepare(&root, Policy::DesktopLogin).unwrap().xwayland);
    assert!(!prepare(&root, Policy::DesktopReload).unwrap().xwayland);
    fs::write(&root, base).unwrap();
    fs::write(&layer, "version=1").unwrap();
    assert!(!prepare(&root, Policy::DesktopReload).unwrap().xwayland);
}

#[test]
fn malformed_xwayland_reload_keeps_the_last_valid_settings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(
        &path,
        "version=1\ndesktop.xwayland=true\ntouchpad.tap=false",
    )
    .unwrap();
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let mut active = source.load().await.unwrap();
        let signal = PollFd::new(source.signal).unwrap();
        fs::write(
            &path,
            "version=1\ndesktop.xwayland='false'\ntouchpad.tap=true",
        )
        .unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(active.xwayland);
        assert!(!active.pads.default.tap);
        fs::write(&path, "version=1\ndesktop.xwayland=true\ntouchpad.tap=true").unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(active.xwayland);
        assert!(active.pads.default.tap);
    });
    mask.thread_set_mask().unwrap();
}
