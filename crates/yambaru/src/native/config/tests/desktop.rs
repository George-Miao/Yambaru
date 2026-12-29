use super::*;

#[test]
fn bindings_replace_desktop_defaults_without_interpreting_arguments() {
    let file: File = toml::from_str("version=1\n[keyboard]\nrepeat_rate_hz=0").unwrap();
    let profile = file.keyboard.resolve(true).unwrap();
    assert_eq!(profile.repeat_rate_hz, 0);
    assert_eq!(profile.bindings, keyboard::Profile::desktop().bindings);

    let file: File = toml::from_str("version=1\n[keyboard]\nbindings=[]").unwrap();
    assert_eq!(file.keyboard.resolve(true).unwrap().bindings, Some(vec![]));

    let file: File = toml::from_str(
        r#"
        version = 1
        [[keyboard.bindings]]
        symbol = "Return"
        modifiers = ["super"]
        action = "spawn"
        command = ["/path with spaces/tool", "", "$HOME", "*", "a; b"]
        trigger = "release"
        "#,
    )
    .unwrap();
    let bindings = file.keyboard.resolve(true).unwrap().bindings.unwrap();
    let [binding] = bindings.as_slice() else {
        panic!("an explicit binding must replace, not extend, the desktop defaults");
    };
    assert_eq!(binding.trigger, Trigger::Release);
    let Action::Spawn(argv) = &binding.action else {
        panic!("expected a spawn binding");
    };
    assert_eq!(
        &**argv,
        ["/path with spaces/tool", "", "$HOME", "*", "a; b"]
    );
}

#[test]
fn extra_bindings_extend_only_the_selected_desktop_shortcuts() {
    let extra = r#"
        [[keyboard.extra_bindings]]
        symbol = "Home"
        action = "move-to-previous-workspace"
        cooldown_ms = 200

        [[keyboard.extra_bindings]]
        code = 107
        action = "move-to-next-workspace"

        [[keyboard.extra_bindings]]
        code = 33
        action = "toggle-maximized"
        cooldown_ms = 150

        [[keyboard.extra_bindings]]
        symbol = "comma"
        modifiers = ["super"]
        action = "toggle-fullscreen"
        trigger = "press"

        [[keyboard.extra_bindings]]
        symbol = "space"
        modifiers = ["super", "ctrl"]
        action = "toggle-floating"
        cooldown_ms = 250
    "#;
    let defaults = keyboard::Profile::desktop().bindings.unwrap();
    for (base, expected) in [("", defaults.as_slice()), ("keyboard.bindings=[]", &[][..])] {
        let text = format!("version=1\n{base}\n{extra}");
        let file: File = toml::from_str(&text).unwrap();
        let bindings = file.keyboard.resolve(true).unwrap().bindings.unwrap();
        let (base, additions) = bindings.split_at(expected.len());
        assert_eq!(base, expected);
        let [previous, next, maximize, fullscreen, floating] = additions else {
            panic!("expected both moves and all three toggles after the selected shortcuts");
        };
        assert_eq!(previous.action, Action::MoveToPreviousWorkspace);
        assert_eq!(previous.key, Key::Symbol("Home".into()));
        assert_eq!(previous.cooldown_ms, 200);
        assert_eq!(next.action, Action::MoveToNextWorkspace);
        assert_eq!(next.key, Key::Code(107));
        assert_eq!(maximize.action, Action::ToggleMaximized);
        assert_eq!(maximize.key, Key::Code(33));
        assert_eq!(maximize.trigger, Trigger::Press);
        assert_eq!(maximize.cooldown_ms, 150);
        assert_eq!(fullscreen.action, Action::ToggleFullscreen);
        assert_eq!(fullscreen.key, Key::Symbol("comma".into()));
        assert!(fullscreen.modifiers.logo);
        assert_eq!(floating.action, Action::ToggleFloating);
        assert_eq!(floating.trigger, Trigger::Press);
        assert_eq!(floating.cooldown_ms, 250);
        parse(text.as_bytes(), Policy::DesktopLogin).unwrap();
    }
}

#[test]
fn extra_bindings_require_desktop_even_when_empty() {
    for extra in [
        "keyboard.extra_bindings=[]",
        "[[keyboard.extra_bindings]]\ncode=33\naction='next-layout'",
    ] {
        let text = format!("version=1\n{extra}");
        let error = parse(text.as_bytes(), Policy::Native).err().unwrap();
        assert!(error.to_string().contains("requires --desktop"), "{error}");
        parse(text.as_bytes(), Policy::DesktopLogin).unwrap();
    }
}

#[test]
fn extra_bindings_cannot_shadow_a_chord_in_any_layout() {
    for (base, key) in [
        ("", "symbol='q'\nmodifiers=['super']"),
        ("", "code=33\nmodifiers=['super']"),
        ("", "symbol='m'\nmodifiers=['super']"),
        // Physical M on US produces a comma on French AZERTY.
        ("", "symbol='comma'\nmodifiers=['super']"),
        ("", "symbol='s'\nmodifiers=['shift','super']"),
        ("", "code=25\nmodifiers=['super']"),
        ("", "code=25\nmodifiers=['shift','super']"),
        ("", "code=25\nmodifiers=['ctrl','super']"),
        ("", "symbol='space'\nmodifiers=['shift','super']"),
        ("", "symbol='Page_Down'\nmodifiers=['shift','super']"),
        // Physical Y on US is Z on German.
        (
            "[[keyboard.bindings]]\ncode=21\naction='lock'",
            "symbol='z'",
        ),
    ] {
        let text = format!(
            "version=1
             keyboard.layouts=['us','de','fr']
             {base}
             [[keyboard.extra_bindings]]
             {key}
             action='move-to-next-workspace'"
        );
        let error = parse(text.as_bytes(), Policy::DesktopLogin).err().unwrap();
        assert!(
            error.to_string().contains("conflicting keyboard shortcuts"),
            "{error}"
        );
    }
}

#[test]
fn invalid_extra_bindings_reject_the_whole_profile() {
    for binding in [
        "code=33\nsymbol='f'\naction='focus-up'",
        "code=33\naction='spawn'\ncommand=[' ']",
        "code=33\naction='move-to-previous-workspace'\ntrigger='repeat'",
        "code=33\naction='move-to-next-workspace'\ntrigger='release'",
        "code=33\naction='lock'\ncooldown_ms=1",
    ] {
        let text = format!("version=1\n[[keyboard.extra_bindings]]\n{binding}");
        assert!(
            parse(text.as_bytes(), Policy::DesktopLogin).is_err(),
            "accepted {binding}"
        );
    }
}

#[test]
fn native_rejects_desktop_commands_but_keeps_layout_switching() {
    for action in [
        "'close'",
        "'quit'",
        "'spawn'\ncommand=['foot']",
        "'toggle-layout'",
        "'toggle-presentation'",
        "'toggle-floating'",
        "'toggle-maximized'",
        "'toggle-fullscreen'",
        "'screenshot'",
        "'screenshot-output'",
        "'screenshot-window'",
        "'previous-workspace'",
        "'next-workspace'",
        "'move-to-previous-workspace'",
        "'move-to-next-workspace'",
    ] {
        let text = format!("version=1\n[[keyboard.bindings]]\ncode=33\naction={action}");
        let error = parse(text.as_bytes(), Policy::Native).err().unwrap();
        assert!(error.to_string().contains("requires --desktop"), "{error}");
        parse(text.as_bytes(), Policy::DesktopLogin).unwrap();
    }
    let file: File =
        toml::from_str("version=1\n[[keyboard.bindings]]\ncode=33\naction='next-layout'").unwrap();
    let bindings = file.keyboard.resolve(false).unwrap().bindings.unwrap();
    assert_eq!(bindings[0].action, Action::NextLayout);
}

#[test]
fn toggles_and_screenshots_require_a_press() {
    for action in [
        "toggle-presentation",
        "toggle-floating",
        "toggle-maximized",
        "toggle-fullscreen",
        "screenshot",
        "screenshot-output",
        "screenshot-window",
    ] {
        for list in ["bindings", "extra_bindings"] {
            for trigger in ["release", "repeat"] {
                let text = format!(
                    "version=1\n[[keyboard.{list}]]\ncode=33\naction='{action}'\ntrigger='\
                     {trigger}'"
                );
                let error = parse(text.as_bytes(), Policy::DesktopLogin).err().unwrap();
                assert!(
                    error.to_string().contains("press"),
                    "{list}: {action} on {trigger}: {error}"
                );
            }
        }
    }
}

#[test]
fn invalid_commands_reject_the_whole_profile() {
    for action in [
        "'spawn'",
        "'spawn'\ncommand='foot -e tool'",
        "'spawn'\ncommand=[]",
        "'spawn'\ncommand=['  ', 'foot']",
        r#"'spawn'
command=['foot', "a\u0000b"]"#,
        "'spawn'\ncommand=['foot']\ntrigger='repeat'",
        "'close'\ntrigger='repeat'",
        "'quit'\ntrigger='repeat'",
        "'quit'\ncommand=[]",
        "'overview'\ncommand=['foot']",
    ] {
        let text = format!("version=1\n[[keyboard.bindings]]\ncode=33\naction={action}");
        assert!(
            parse(text.as_bytes(), Policy::DesktopLogin).is_err(),
            "accepted {action}"
        );
    }
    let commands = "['foot'],".repeat(33);
    let text = format!("version=1\n[desktop]\nautostart=[{commands}]");
    assert!(parse(text.as_bytes(), Policy::DesktopLogin).is_err());
}

#[test]
fn desktop_rejects_non_sdr_and_hooks_before_asset_loading() {
    for (setting, reason) in [
        ("[outputs.DP-1]\nmode='hdr'", "SDR"),
        ("[outputs.DP-1]\nmode='auto'", "SDR"),
        ("[scene]\neffect='/missing'", "scene.effect"),
        ("[scene.window]\nhook='/missing'", "scene.window.hook"),
    ] {
        let text = format!("version=1\n{setting}");
        for policy in [Policy::DesktopLogin, Policy::DesktopReload] {
            let error = parse(text.as_bytes(), policy).err().unwrap();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(error.to_string().contains(reason), "{error}");
        }
    }
}

#[test]
fn only_login_publishes_autostart_and_invalid_reloads_preserve_live_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("desktop.toml");
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    let native = Source::new(path.clone(), false).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let initial = "version=1\n[desktop]\nautostart=[['foot','', \
                       '$HOME'],['second']]\n[scene.window]\nring=4";
        std::fs::write(&path, initial).unwrap();
        let error = native.load().await.err().unwrap();
        assert!(error.to_string().contains("[desktop] requires --desktop"));
        let mut active = source.load().await.unwrap();
        let commands = std::mem::take(&mut active.autostart);
        assert_eq!(commands.len(), 2);
        assert_eq!(&*commands[0], ["foot", "", "$HOME"]);
        assert_eq!(&*commands[1], ["second"]);
        let signal = PollFd::new(source.signal).unwrap();
        for invalid in [
            "[desktop]\nautostart=[['first'],[' ']]",
            "[desktop]\nautostart=[[]]",
            r#"[desktop]
autostart=[["foot", "\u0000"]]"#,
            "[[keyboard.bindings]]\ncode=33\naction='spawn'\ncommand=[]",
        ] {
            std::fs::write(
                &path,
                format!("version=1\n[touchpad]\ndrag=false\n{invalid}"),
            )
            .unwrap();
            hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
            assert!(active.pads.default.drag);
            assert_eq!(active.window.as_ref().unwrap().profile.style.ring, 4);
        }
        let next = r#"version = 1

[desktop]
autostart = [["foot"]]

[[keyboard.bindings]]
code = 28
modifiers = ["super"]
trigger = "release"
action = "spawn"
command = ["foot"]

[[keyboard.bindings]]
code = 16
modifiers = ["super", "shift"]
action = "quit"
"#;
        std::fs::write(&path, next).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(active.window.is_none());
        assert!(active.autostart.is_empty());
        let login = load(&path, Policy::DesktopLogin).await.unwrap();
        assert_eq!(login.autostart.len(), 1);
        assert_eq!(&*login.autostart[0], ["foot"]);
    });
    mask.thread_set_mask().unwrap();
}
