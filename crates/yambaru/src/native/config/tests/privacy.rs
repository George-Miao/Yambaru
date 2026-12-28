use std::fs;

use super::*;

#[test]
fn only_desktop_compares_exact_private_ids_as_a_set() {
    let text = b"version=1\nscene.private_apps=['mail','Mail','mail']";
    let native = parse(text, Policy::Native).unwrap();
    assert_eq!(native.graphics.private_apps, ["mail", "Mail", "mail"]);
    let desktop = parse(text, Policy::DesktopLogin).unwrap();
    assert_eq!(desktop.graphics.private_apps, ["Mail", "mail"]);
}

#[test]
fn private_ids_do_not_inherit_placement_limits() {
    let mut ids: Vec<_> = (0..64).map(|i| format!("app{i:02}")).collect();
    ids.push("z".repeat(256));
    let text = format!("version=1\nscene.private_apps={ids:?}");
    let desktop = parse(text.as_bytes(), Policy::DesktopLogin).unwrap();
    assert_eq!(desktop.graphics.private_apps, ids);
}

#[test]
fn layered_privacy_edits_are_validated_before_reload_and_can_be_cleared() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(
        dir.path().join("base.toml"),
        "version=1\nscene.private_apps=['notes','chat']\ntouchpad.tap=false",
    )
    .unwrap();
    let base = "version=1\ninclude=['base.toml']";
    fs::write(&path, base).unwrap();
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let mut active = source.load().await.unwrap();
        assert_eq!(active.graphics.private_apps, ["chat", "notes"]);
        assert!(!active.pads.default.tap);
        let signal = PollFd::new(source.signal).unwrap();
        fs::write(
            &path,
            format!("{base}\nscene.private_apps=['chat','notes','chat']\ntouchpad.tap=true"),
        )
        .unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.graphics.private_apps, ["chat", "notes"]);
        assert!(active.pads.default.tap);

        fs::write(
            &path,
            format!("{base}\nscene.private_apps=['vault',' vault']"),
        )
        .unwrap();
        let error = check(&path).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        let message = error.to_string();
        assert!(message.contains("check private app IDs"), "{message}");
        assert!(!message.contains("vault"));
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.graphics.private_apps, ["chat", "notes"]);
        assert!(active.pads.default.tap);

        fs::write(
            &path,
            format!("{base}\nscene.private_apps=['vault','vault']"),
        )
        .unwrap();
        assert_eq!(check(&path).unwrap().graphics.private_apps, ["vault"]);
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.graphics.private_apps, ["vault"]);
        assert!(!active.pads.default.tap);

        fs::write(&path, format!("{base}\nscene.private_apps=[]")).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(active.graphics.private_apps.is_empty());
    });
    mask.thread_set_mask().unwrap();
}
