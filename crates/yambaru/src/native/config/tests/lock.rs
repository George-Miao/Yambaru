use std::fs;

use super::*;

const LOCK: &str = "[[keyboard.bindings]]\ncode=38\nmodifiers=['super']\naction='lock'";

#[test]
fn lock_requires_desktop_and_an_immediate_press() {
    let binding = format!("version=1\n{LOCK}");
    let error = parse(binding.as_bytes(), Policy::Native).err().unwrap();
    assert!(error.to_string().contains("requires --desktop"), "{error}");
    let profile = parse(binding.as_bytes(), Policy::DesktopLogin).unwrap();
    assert_eq!(profile.idle_lock, None);
    for option in [
        "trigger='release'",
        "trigger='repeat'",
        "cooldown_ms=1",
        "command=['other']",
    ] {
        let text = format!("{binding}\n{option}");
        assert!(
            parse(text.as_bytes(), Policy::DesktopLogin).is_err(),
            "accepted {option}"
        );
    }
}

#[test]
fn desktop_timeouts_require_positive_integer_seconds() {
    for name in ["idle_lock_seconds", "lock_display_off_seconds"] {
        let settings = format!("version=1\n[desktop]\n{name}");
        let text = format!("{settings}=15");
        let error = parse(text.as_bytes(), Policy::Native).err().unwrap();
        assert!(
            error.to_string().contains("[desktop] requires --desktop"),
            "{error}"
        );
        for seconds in ["0", "-1", "86401", "1.0", "'30'", "false"] {
            let text = format!("{settings}={seconds}");
            assert!(
                parse(text.as_bytes(), Policy::DesktopLogin).is_err(),
                "accepted {name}={seconds}"
            );
        }
    }
}

#[test]
fn idle_timeout_and_bindings_apply_as_one_reload_without_replaying_autostart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let layer = dir.path().join("idle.toml");
    fs::write(
        &path,
        "version=1\ninclude=['idle.toml']\n[desktop]\nautostart=[['foot']]",
    )
    .unwrap();
    fs::write(
        &layer,
        "version=1
         desktop.idle_lock_seconds=86400
         desktop.lock_display_off_seconds=15
         touchpad.tap=false",
    )
    .unwrap();
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let mut active = source.load().await.unwrap();
        assert_eq!(active.idle_lock, Some(Duration::from_secs(86_400)));
        assert!(!active.autostart.is_empty());
        let signal = PollFd::new(source.signal).unwrap();
        for invalid in [
            "desktop.idle_lock_seconds=0".to_owned(),
            "desktop.idle_lock_seconds=1\ndesktop.lock_display_off_seconds=0".to_owned(),
            format!("desktop.idle_lock_seconds=1\n{LOCK}\ntrigger='release'"),
        ] {
            fs::write(&layer, format!("version=1\ntouchpad.tap=true\n{invalid}")).unwrap();
            hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
            assert_eq!(active.idle_lock, Some(Duration::from_secs(86_400)));
            assert_eq!(active.lock_display_off, Some(Duration::from_secs(15)));
            assert!(!active.pads.default.tap);
        }
        fs::write(
            &layer,
            format!(
                "version=1\ntouchpad.tap=true\ndesktop.idle_lock_seconds=1\n{LOCK}\ntrigger='\
                 press'\ncooldown_ms=0"
            ),
        )
        .unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.idle_lock, Some(Duration::from_secs(1)));
        assert_eq!(active.lock_display_off, None);
        assert!(active.pads.default.tap);
        assert!(active.autostart.is_empty());
        fs::write(&layer, "version=1").unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.idle_lock, None);
        assert!(active.autostart.is_empty());
    });
    mask.thread_set_mask().unwrap();
}
