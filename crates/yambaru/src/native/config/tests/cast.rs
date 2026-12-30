use std::fs;

use super::*;

const ENABLED: &str = "version=1\ndesktop.screencast=true";
const STOP: &str =
    "[[keyboard.bindings]]\ncode=31\nmodifiers=['super','shift']\naction='stop-sharing'";

#[test]
fn sharing_requires_desktop_opt_in_and_an_immediate_stop() {
    let disabled = parse(b"version=1\nkeyboard.bindings=[]", Policy::DesktopLogin).unwrap();
    assert!(!disabled.screencast);
    for setting in ["desktop.screencast=true", "desktop.screencast=false", STOP] {
        let text = format!("version=1\n{setting}");
        let error = parse(text.as_bytes(), Policy::Native).err().unwrap();
        assert!(error.to_string().contains("requires --desktop"), "{error}");
    }
    for value in ["1", "'true'", "{enabled=true}"] {
        let text = format!("version=1\ndesktop.screencast={value}");
        assert!(
            parse(text.as_bytes(), Policy::DesktopLogin).is_err(),
            "accepted {value}"
        );
    }
    for option in [
        "trigger='release'",
        "trigger='repeat'",
        "cooldown_ms=1",
        "command=['app']",
    ] {
        let text = format!("{ENABLED}\n{STOP}\n{option}");
        assert!(
            parse(text.as_bytes(), Policy::DesktopLogin).is_err(),
            "accepted {option}"
        );
    }
}

#[test]
fn replacement_shortcuts_must_cover_every_effective_layout() {
    let base = format!("{ENABLED}\nkeyboard.layouts=['us','ru']");
    let defaults = parse(base.as_bytes(), Policy::DesktopLogin).unwrap();
    assert!(defaults.screencast);
    assert!(defaults.keyboard.unwrap().can_stop_sharing());
    for replacement in [
        "keyboard.bindings=[]",
        "[[keyboard.bindings]]\ncode=38\naction='lock'",
        "[[keyboard.bindings]]\ncode=31\naction='switch-sharing'",
        "[[keyboard.bindings]]\nsymbol='s'\naction='stop-sharing'",
    ] {
        let text = format!("{base}\n{replacement}");
        let error = parse(text.as_bytes(), Policy::DesktopLogin).err().unwrap();
        assert!(error.to_string().contains("stop-sharing"), "{error}");
    }
    let physical = format!("{base}\n{STOP}\ntrigger='press'\ncooldown_ms=0");
    let profile = parse(physical.as_bytes(), Policy::DesktopLogin).unwrap();
    assert!(profile.keyboard.unwrap().can_stop_sharing());
}

#[test]
fn included_extra_stop_must_survive_the_final_layouts_and_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(
        dir.path().join("layer.toml"),
        "version=1\n[[keyboard.extra_bindings]]\ncode=31\naction='stop-sharing'",
    )
    .unwrap();
    let root = format!(
        "{ENABLED}\ninclude=['layer.toml']\nkeyboard.layouts=['us','ru']\nkeyboard.bindings=[]"
    );
    fs::write(&path, &root).unwrap();
    assert!(check(&path).unwrap().keyboard.unwrap().can_stop_sharing());

    for replacement in [
        "keyboard.extra_bindings=[]",
        "[[keyboard.extra_bindings]]\ncode=33\naction='move-to-next-workspace'",
        "[[keyboard.extra_bindings]]\nsymbol='s'\naction='stop-sharing'",
    ] {
        fs::write(&path, format!("{root}\n{replacement}")).unwrap();
        let error = check(&path).err().unwrap();
        assert!(error.to_string().contains("stop-sharing"), "{error}");
    }

    fs::write(
        &path,
        format!("{ENABLED}\ninclude=['layer.toml']\nkeyboard.extra_bindings=[]\n{STOP}"),
    )
    .unwrap();
    assert!(check(&path).unwrap().keyboard.unwrap().can_stop_sharing());
}

#[test]
fn merged_sharing_policy_rejects_a_reload_that_removes_the_last_stop() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let layer = dir.path().join("bindings.toml");
    let root = "version=1\ninclude=['bindings.toml']";
    fs::write(&path, root).unwrap();
    let protected = format!("{ENABLED}\nscene.private_apps=['org.example.Secret']");
    fs::write(&layer, format!("{protected}\ntouchpad.tap=false\n{STOP}")).unwrap();
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let mut active = source.load().await.unwrap();
        let signal = PollFd::new(source.signal).unwrap();
        fs::write(
            &path,
            format!(
                "{root}
                 scene.private_apps = []
                 touchpad.tap = true
                 keyboard.layouts = ['us']
                 [[keyboard.extra_bindings]]
                 symbol = 's'
                 modifiers = ['super', 'shift']
                 action = 'spawn'
                 command = ['private-program']"
            ),
        )
        .unwrap();
        let message = check(&path).err().unwrap().to_string();
        assert!(message.contains("check keyboard settings"), "{message}");
        assert!(!message.contains("private-program"));
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(!active.pads.default.tap);
        assert!(active.keyboard.as_ref().unwrap().can_stop_sharing());
        assert_eq!(active.graphics.private_apps, ["org.example.Secret"]);

        fs::write(
            &path,
            format!("{root}\nkeyboard.bindings=[]\ntouchpad.tap=true"),
        )
        .unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(active.screencast);
        assert!(!active.pads.default.tap);
        assert!(active.keyboard.as_ref().unwrap().can_stop_sharing());
        assert_eq!(active.graphics.private_apps, ["org.example.Secret"]);

        // Explicit false overrides the included opt-in. The daemon must see
        // this change on HUP to reject it before touching the live session.
        fs::write(
            &path,
            format!("{root}\ndesktop.screencast=false\nkeyboard.bindings=[]"),
        )
        .unwrap();
        for policy in [Policy::DesktopLogin, Policy::DesktopReload] {
            let disabled = load(&path, policy).await.unwrap();
            assert!(!disabled.screencast);
            assert!(!disabled.keyboard.unwrap().can_stop_sharing());
        }
        fs::write(&path, format!("{root}\ntouchpad.tap=true")).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(active.screencast);
        assert!(active.pads.default.tap);
        assert!(active.keyboard.unwrap().can_stop_sharing());
        assert_eq!(active.graphics.private_apps, ["org.example.Secret"]);
    });
    mask.thread_set_mask().unwrap();
}
