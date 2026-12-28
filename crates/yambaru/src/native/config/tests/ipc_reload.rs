use std::fs;

use super::*;

#[test]
fn ipc_reload_requires_an_explicit_desktop_boolean() {
    for value in ["true", "false"] {
        let text = format!("version=1\n[desktop]\nipc_reload={value}");
        let error = parse(text.as_bytes(), Policy::Native).err().unwrap();
        assert!(error.to_string().contains("requires --desktop"), "{error}");
    }
    for setting in [
        "desktop.ipc_reload='true'",
        "desktop.ipc_reload=1",
        "desktop.ipc_reload=[true]",
        "desktop.ipc_reload={enabled=true}",
        "ipc_reload=true",
        "desktop.ipc_reload=true\ndesktop.reload_path='other.toml'",
        "desktop.ipc_reload=true\n[[keyboard.bindings]]\ncode=23\naction='reload'",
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

#[test]
fn reload_candidates_preserve_the_effective_startup_flag_for_comparison() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let base = dir.path().join("base.toml");
    let include = "version=1\ninclude=['base.toml']";
    fs::write(
        &base,
        "version=1\n[desktop]\nipc_reload=true\nautostart=[['foot']]",
    )
    .unwrap();
    fs::write(&path, include).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        assert!(!ProfileSet::desktop().await.unwrap().ipc_reload);
        let login = check(&path).unwrap();
        assert!(login.ipc_reload);
        assert_eq!(&*login.autostart[0], ["foot"]);
        let candidate = load(&path, Policy::DesktopReload).await.unwrap();
        assert!(candidate.ipc_reload);
        assert!(candidate.autostart.is_empty());

        fs::write(&path, format!("{include}\ndesktop.ipc_reload=false")).unwrap();
        assert!(!check(&path).unwrap().ipc_reload);
        assert!(!load(&path, Policy::DesktopReload).await.unwrap().ipc_reload);

        // Removing the opt-in must also reach the restart-only guard as false.
        fs::write(&path, "version=1\n[desktop]\nidle_lock_seconds=60").unwrap();
        assert!(!check(&path).unwrap().ipc_reload);
        assert!(!load(&path, Policy::DesktopReload).await.unwrap().ipc_reload);
    });
}

#[test]
fn invalid_included_opt_in_rejects_the_entire_hangup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let base = dir.path().join("base.toml");
    fs::write(&path, "version=1\ninclude=['base.toml']").unwrap();
    fs::write(
        &base,
        "version=1\ndesktop.ipc_reload=true\ntouchpad.tap=false",
    )
    .unwrap();
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let mut active = source.load().await.unwrap();
        let signal = PollFd::new(source.signal).unwrap();
        fs::write(
            &base,
            "version=1\ndesktop.ipc_reload='bad-value'\ntouchpad.tap=true",
        )
        .unwrap();
        let error = check(&path).err().unwrap();
        assert!(!error.to_string().contains("bad-value"));
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(active.ipc_reload);
        assert!(!active.pads.default.tap);

        fs::write(
            &base,
            "version=1\ndesktop.ipc_reload=true\ntouchpad.tap=true",
        )
        .unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(active.ipc_reload);
        assert!(active.pads.default.tap);
    });
    mask.thread_set_mask().unwrap();
}
