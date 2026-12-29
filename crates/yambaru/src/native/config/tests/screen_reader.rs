use std::fs;

use super::*;

#[test]
fn screen_reader_is_a_desktop_only_boolean() {
    for text in ["version=1", "version=1\n[desktop]"] {
        assert!(
            !parse(text.as_bytes(), Policy::DesktopLogin)
                .unwrap()
                .screen_reader
        );
    }
    for enabled in [true, false] {
        let text = format!("version=1\n[desktop]\nscreen_reader={enabled}");
        let error = parse(text.as_bytes(), Policy::Native).err().unwrap();
        assert!(error.to_string().contains("[desktop] requires --desktop"));
        let profile = parse(text.as_bytes(), Policy::DesktopLogin).unwrap();
        assert_eq!(profile.screen_reader, enabled);
    }
    for value in ["1", "'true'", "['reader']", "{ enabled=true }"] {
        let text = format!("version=1\ndesktop.screen_reader={value}");
        assert!(
            parse(text.as_bytes(), Policy::DesktopLogin).is_err(),
            "accepted {value}"
        );
    }
}

#[test]
fn included_opt_in_can_be_overridden_but_invalid_reload_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let root = "version=1\ninclude=['access.toml']";
    fs::write(
        dir.path().join("access.toml"),
        "version=1\ndesktop.screen_reader=true",
    )
    .unwrap();
    fs::write(&path, format!("{root}\ndesktop.screen_reader=false")).unwrap();
    assert!(!check(&path).unwrap().screen_reader);
    assert!(!prepare(&path, Policy::DesktopReload).unwrap().screen_reader);

    fs::write(&path, format!("{root}\ntouchpad.tap=false")).unwrap();
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let mut active = source.load().await.unwrap();
        assert!(active.screen_reader);
        let signal = PollFd::new(source.signal).unwrap();
        fs::write(
            &path,
            format!("{root}\ntouchpad.tap=true\ndesktop.screen_reader='false'"),
        )
        .unwrap();
        assert!(check(&path).is_err());
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(active.screen_reader);
        assert!(!active.pads.default.tap);

        fs::write(&path, format!("{root}\ntouchpad.tap=true")).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(active.screen_reader);
        assert!(active.pads.default.tap);
    });
    mask.thread_set_mask().unwrap();
}
