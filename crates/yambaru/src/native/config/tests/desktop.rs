use super::*;

#[test]
fn drm_lease_requires_explicit_desktop_opt_in() {
    let enabled = b"version=1\n[desktop]\ndrm_lease=true";
    let error = parse(enabled, Policy::Native).err().unwrap();
    assert!(error.to_string().contains("requires --desktop"), "{error}");
    for policy in [Policy::DesktopLogin, Policy::DesktopReload] {
        assert!(parse(enabled, policy).unwrap().graphics.drm_lease);
        for profile in [
            "version=1",
            "version=1\n[desktop]",
            "version=1\ndesktop.drm_lease=false",
        ] {
            assert!(
                !parse(profile.as_bytes(), policy)
                    .unwrap()
                    .graphics
                    .drm_lease
            );
        }
    }
}

#[test]
fn render_node_is_a_desktop_only_preference() {
    let text = b"version=1\n[desktop]\nrender_node='/dev/dri/renderD129'";
    let error = parse(text, Policy::Native).err().unwrap();
    assert!(error.to_string().contains("requires --desktop"), "{error}");
    for policy in [Policy::DesktopLogin, Policy::DesktopReload] {
        assert_eq!(
            parse(text, policy).unwrap().graphics.render_node,
            Some("/dev/dri/renderD129".parse().unwrap())
        );
        assert!(
            parse(b"version=1", policy)
                .unwrap()
                .graphics
                .render_node
                .is_none()
        );
        assert!(parse(b"version=1\ndesktop.render_node=129", policy).is_err());
    }
}

#[test]
fn presentation_counter_is_opt_in_and_desktop_only() {
    let text = b"version=1\n[desktop]\nshow_fps=true";
    assert!(parse(text, Policy::DesktopLogin).unwrap().show_fps);
    assert!(parse(text, Policy::Native).is_err());
    for profile in [
        "version=1",
        "version=1\n[desktop]",
        "version=1\ndesktop.show_fps=false",
    ] {
        assert!(
            !parse(profile.as_bytes(), Policy::DesktopLogin)
                .unwrap()
                .show_fps
        );
    }
    assert!(parse(b"version=1\ndesktop.show_fps=1", Policy::DesktopLogin).is_err());
}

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
fn shortcut_help_and_labels_survive_combining_desktop_bindings() {
    let label = "é".repeat(48);
    let text = format!(
        r#"
        version = 1
        [[keyboard.bindings]]
        code = 28
        action = "spawn"
        command = ["foot"]
        trigger = "release"
        label = "{label}"

        [[keyboard.extra_bindings]]
        symbol = "F1"
        action = "shortcut-help"
        label = "?"
        "#
    );
    let file: File = toml::from_str(&text).unwrap();
    let profile = file.keyboard.resolve(true).unwrap();
    let bindings = profile.bindings.as_ref().unwrap();
    assert_eq!(bindings[0].label.as_deref(), Some(label.as_str()));
    assert_eq!(bindings[0].trigger, Trigger::Release);
    assert_eq!(bindings[1].action, Action::ShortcutHelp);
    assert_eq!(bindings[1].label.as_deref(), Some("?"));
    profile.prepare().unwrap();
}

#[test]
fn invalid_shortcut_labels_reject_the_profile_without_quoting_values() {
    let oversized = format!("'private{}'", "é".repeat(45));
    for label in [
        "''",
        "' private'",
        r#""private\u00a0""#,
        r#""pri\nvate""#,
        r#""private\u0081text""#,
        &oversized,
        "123456789",
    ] {
        let text = format!(
            "version=1\n[[keyboard.extra_bindings]]\ncode=59\naction='overview'\nlabel={label}"
        );
        for policy in [Policy::DesktopLogin, Policy::DesktopReload] {
            let error = parse(text.as_bytes(), policy).err().unwrap();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            let message = error.to_string();
            assert!(!message.contains("private") && !message.contains("123456789"));
        }
    }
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
        symbol = "f"
        modifiers = ["super", "ctrl"]
        action = "toggle-simulated-fullscreen"
        cooldown_ms = 175

        [[keyboard.extra_bindings]]
        symbol = "space"
        modifiers = ["super", "ctrl"]
        action = "toggle-floating"
        cooldown_ms = 250

        [[keyboard.extra_bindings]]
        symbol = "t"
        modifiers = ["super", "ctrl"]
        action = "toggle-always-on-top"
        cooldown_ms = 225

        [[keyboard.extra_bindings]]
        code = 20
        modifiers = ["super", "ctrl", "shift"]
        action = "toggle-sticky"
        cooldown_ms = 200

        [[keyboard.extra_bindings]]
        code = 47
        modifiers = ["super", "ctrl"]
        action = "toggle-vertical"
        cooldown_ms = 100

        [[keyboard.extra_bindings]]
        code = 34
        modifiers = ["super", "ctrl"]
        action = "toggle-grid"
        cooldown_ms = 100

        [[keyboard.extra_bindings]]
        code = 50
        modifiers = ["super", "ctrl"]
        action = "toggle-monocle"
        cooldown_ms = 125

        [[keyboard.extra_bindings]]
        code = 32
        modifiers = ["super", "ctrl"]
        action = "toggle-deck"
        cooldown_ms = 150

        [[keyboard.extra_bindings]]
        code = 48
        action = "toggle-split"
        cooldown_ms = 150

        [[keyboard.extra_bindings]]
        symbol = "b"
        modifiers = ["shift"]
        action = "rotate-split"

        [[keyboard.extra_bindings]]
        code = 48
        modifiers = ["ctrl"]
        action = "cycle-split"

        [[keyboard.extra_bindings]]
        code = 60
        action = "increase-master-count"
        cooldown_ms = 150

        [[keyboard.extra_bindings]]
        code = 61
        action = "decrease-master-count"

        [[keyboard.extra_bindings]]
        code = 62
        action = "cycle-master-width"

        [[keyboard.extra_bindings]]
        code = 26
        modifiers = ["super", "ctrl"]
        action = "stack-left"
        cooldown_ms = 150

        [[keyboard.extra_bindings]]
        code = 27
        modifiers = ["super", "ctrl"]
        action = "unstack"

        [[keyboard.extra_bindings]]
        symbol = "Tab"
        modifiers = ["super", "ctrl"]
        action = "toggle-tabs"
        cooldown_ms = 125

        [[keyboard.extra_bindings]]
        symbol = "r"
        action = "cycle-width"
        cooldown_ms = 100

        [[keyboard.extra_bindings]]
        code = 17
        action = "toggle-fit"

        [[keyboard.extra_bindings]]
        code = 19
        modifiers = ["super", "ctrl", "shift"]
        action = "cycle-height"

        [[keyboard.extra_bindings]]
        symbol = "w"
        modifiers = ["super", "ctrl"]
        action = "reset-height"

        [[keyboard.extra_bindings]]
        code = 13
        modifiers = ["super", "ctrl", "shift"]
        action = "stash"
        cooldown_ms = 200

        [[keyboard.extra_bindings]]
        symbol = "equal"
        modifiers = ["super"]
        action = "toggle-scratchpad"

        [[keyboard.extra_bindings]]
        code = 13
        modifiers = ["super", "ctrl"]
        action = "cycle-scratchpad"
        cooldown_ms = 100
    "#;
    let plain = Modifiers::default();
    let logo = Modifiers {
        logo: true,
        ..plain
    };
    let ctrl = Modifiers { ctrl: true, ..logo };
    let ctrl_shift = Modifiers {
        shift: true,
        ..ctrl
    };
    let press = |key, modifiers, action, cooldown_ms| keyboard::Binding {
        key,
        modifiers,
        action,
        label: None,
        trigger: Trigger::Press,
        cooldown_ms,
    };
    let symbol = |name: &str| Key::Symbol(name.into());
    let extras = [
        press(symbol("Home"), plain, Action::MoveToPreviousWorkspace, 200),
        press(Key::Code(107), plain, Action::MoveToNextWorkspace, 0),
        press(Key::Code(33), plain, Action::ToggleMaximized, 150),
        press(symbol("comma"), logo, Action::ToggleFullscreen, 0),
        press(symbol("f"), ctrl, Action::ToggleSimulatedFullscreen, 175),
        press(symbol("space"), ctrl, Action::ToggleFloating, 250),
        press(symbol("t"), ctrl, Action::ToggleAlwaysOnTop, 225),
        press(Key::Code(20), ctrl_shift, Action::ToggleSticky, 200),
        press(Key::Code(47), ctrl, Action::ToggleVertical, 100),
        press(Key::Code(34), ctrl, Action::ToggleGrid, 100),
        press(Key::Code(50), ctrl, Action::ToggleMonocle, 125),
        press(Key::Code(32), ctrl, Action::ToggleDeck, 150),
        press(Key::Code(48), plain, Action::ToggleSplit, 150),
        press(
            symbol("b"),
            Modifiers {
                shift: true,
                ..plain
            },
            Action::RotateSplit,
            0,
        ),
        press(
            Key::Code(48),
            Modifiers {
                ctrl: true,
                ..plain
            },
            Action::CycleSplit,
            0,
        ),
        press(Key::Code(60), plain, Action::IncreaseMasterCount, 150),
        press(Key::Code(61), plain, Action::DecreaseMasterCount, 0),
        press(Key::Code(62), plain, Action::CycleMasterWidth, 0),
        press(Key::Code(26), ctrl, Action::StackLeft, 150),
        press(Key::Code(27), ctrl, Action::Unstack, 0),
        press(symbol("Tab"), ctrl, Action::ToggleTabs, 125),
        press(symbol("r"), plain, Action::CycleWidth, 100),
        press(Key::Code(17), plain, Action::ToggleFit, 0),
        press(Key::Code(19), ctrl_shift, Action::CycleHeight, 0),
        press(symbol("w"), ctrl, Action::ResetHeight, 0),
        press(Key::Code(13), ctrl_shift, Action::Stash, 200),
        press(symbol("equal"), logo, Action::ToggleScratchpad, 0),
        press(Key::Code(13), ctrl, Action::CycleScratchpad, 100),
    ];
    let defaults = keyboard::Profile::desktop().bindings.unwrap();
    for (base, expected) in [("", defaults.as_slice()), ("keyboard.bindings=[]", &[][..])] {
        let text = format!("version=1\n{base}\n{extra}");
        let file: File = toml::from_str(&text).unwrap();
        let bindings = file.keyboard.resolve(true).unwrap().bindings.unwrap();
        let (base, additions) = bindings.split_at(expected.len());
        assert_eq!(base, expected);
        assert_eq!(additions, extras);
        parse(text.as_bytes(), Policy::DesktopLogin).unwrap();
    }
}

#[test]
fn zoom_actions_resolve_in_desktop_and_mode_bindings_on_reload() {
    let text = r#"
        version = 1
        [keyboard]
        layouts = ["us"]
        extra_bindings = [
            {symbol="F2", modifiers=["super"], action="zoom-in"},
            {code=61, modifiers=["super"], action="zoom-out"},
            {code=62, modifiers=["super"], action="reset-zoom"},
            {code=32, modifiers=["super"], action="enter-mode", name="Display"},
        ]
        modes.Display = [
            {symbol="equal", action="zoom-in"},
            {symbol="minus", action="zoom-out"},
            {code=11, action="reset-zoom"},
        ]
    "#;
    let file: File = toml::from_str(text).unwrap();
    let profile = file.keyboard.resolve(true).unwrap();
    let desktop = profile.bindings.unwrap();
    let extras = &desktop[keyboard::Profile::desktop().bindings.unwrap().len()..];
    for (index, action) in [Action::ZoomIn, Action::ZoomOut, Action::ResetZoom]
        .into_iter()
        .enumerate()
    {
        assert_eq!(extras[index].action, action);
        assert_eq!(profile.modes["Display"][index].action, action);
    }
    parse(text.as_bytes(), Policy::DesktopReload).unwrap();
}

#[test]
fn window_switches_require_desktop_and_an_alt_press() {
    for (name, scope) in [
        ("switch-window", WindowScope::Global),
        ("switch-window-output", WindowScope::Output),
        ("switch-window-workspace", WindowScope::Workspace),
        ("switch-window-app", WindowScope::App),
    ] {
        let base = format!("version=1\n[[keyboard.bindings]]\ncode=33\naction='{name}'");
        let text = format!("{base}\nmodifiers=['alt','shift']");
        let file: File = toml::from_str(&text).unwrap();
        let profile = file.keyboard.resolve(true).unwrap();
        assert_eq!(
            profile.bindings.as_ref().unwrap()[0].action,
            Action::SwitchWindow(scope)
        );
        profile.prepare().unwrap();
        assert!(parse(text.as_bytes(), Policy::Native).is_err());
        assert!(parse(base.as_bytes(), Policy::DesktopLogin).is_err());
        for trigger in ["release", "repeat"] {
            let text = format!("{text}\ntrigger='{trigger}'");
            assert!(parse(text.as_bytes(), Policy::DesktopLogin).is_err());
        }
    }
}

#[test]
fn minimize_requires_restore_after_combining_desktop_bindings() {
    let minimize = "{code=49, action='minimize', cooldown_ms=150}";
    let restore = "{code=50, action='restore-minimized', cooldown_ms=200}";
    let base = "version=1\n[keyboard]\nlayouts=['us','ru']";
    let native = format!("{base}\nbindings=[{minimize}]");
    let error = parse(native.as_bytes(), Policy::Native).err().unwrap();
    assert!(error.to_string().contains("requires --desktop"), "{error}");

    for shortcuts in [
        format!("extra_bindings=[{minimize}]"),
        format!("bindings=[{restore}]"),
        format!("bindings=[{restore}]\nextra_bindings=[{minimize}]"),
    ] {
        let text = format!("{base}\n{shortcuts}");
        parse(text.as_bytes(), Policy::DesktopLogin).unwrap();
    }

    let text = format!("{base}\nbindings=[{minimize}]\nextra_bindings=[{restore}]");
    let file: File = toml::from_str(&text).unwrap();
    let bindings = file.keyboard.resolve(true).unwrap().bindings.unwrap();
    assert_eq!(bindings[0].action, Action::Minimize);
    assert_eq!(bindings[1].action, Action::RestoreMinimized);
    parse(text.as_bytes(), Policy::DesktopLogin).unwrap();

    for shortcuts in [
        format!("bindings=[{minimize}]"),
        format!("bindings=[]\nextra_bindings=[{minimize}]"),
        format!("bindings=[{minimize}, {{symbol='h', action='restore-minimized'}}]"),
    ] {
        let text = format!("{base}\n{shortcuts}");
        for policy in [Policy::DesktopLogin, Policy::DesktopReload] {
            assert!(parse(text.as_bytes(), policy).is_err(), "accepted {text}");
        }
    }
}

#[test]
fn scratchpads_require_stash_and_toggle_after_combining_desktop_bindings() {
    let stash = "{code=49, action='stash'}";
    let toggle = "{code=50, action='toggle-scratchpad'}";
    let cycle = "{code=51, action='cycle-scratchpad'}";
    let named = "{code=52, action='scratchpad', name='notes', command=['foot']}";
    let base = "version=1\n[keyboard]\nlayouts=['us','ru']";
    for binding in [stash, toggle, cycle, named] {
        let native = format!("{base}\nbindings=[{binding}]");
        let error = parse(native.as_bytes(), Policy::Native).err().unwrap();
        assert!(error.to_string().contains("requires --desktop"), "{error}");

        let extended = format!("{base}\nextra_bindings=[{binding}]");
        parse(extended.as_bytes(), Policy::DesktopLogin).unwrap();
    }

    for shortcuts in [
        format!("bindings=[{stash}, {toggle}]"),
        format!("bindings=[{stash}]\nextra_bindings=[{toggle}]"),
        format!("bindings=[{toggle}]\nextra_bindings=[{stash}, {cycle}]"),
    ] {
        let text = format!("{base}\n{shortcuts}");
        parse(text.as_bytes(), Policy::DesktopLogin).unwrap();
    }

    for shortcuts in [
        format!("bindings=[{stash}]"),
        format!("bindings=[{toggle}]"),
        format!("bindings=[]\nextra_bindings=[{cycle}]"),
        format!("bindings=[{named}]"),
        format!("bindings=[{stash}]\nextra_bindings=[{cycle}]"),
        format!("bindings=[{cycle}, {toggle}]"),
        format!("bindings=[{stash}, {{symbol='h', action='toggle-scratchpad'}}]"),
        format!("bindings=[{toggle}, {{symbol='h', action='stash'}}]"),
    ] {
        let text = format!("{base}\n{shortcuts}");
        for policy in [Policy::DesktopLogin, Policy::DesktopReload] {
            assert!(parse(text.as_bytes(), policy).is_err(), "accepted {text}");
        }
    }
}

#[test]
fn tag_bindings_preserve_case_and_punctuation_across_desktop_lists() {
    let name = "St_1.X-y".repeat(8);
    let text = format!(
        r#"
        version = 1
        [[keyboard.bindings]]
        code = 49
        action = "toggle-window-tag"
        name = "{name}"

        [[keyboard.extra_bindings]]
        symbol = "m"
        action = "toggle-workspace-subscription"
        name = "{name}"
        "#
    );
    let file: File = toml::from_str(&text).unwrap();
    let profile = file.keyboard.resolve(true).unwrap();
    let bindings = profile.bindings.as_ref().unwrap();
    let name: Arc<str> = name.into();
    assert_eq!(bindings[0].action, Action::ToggleWindowTag(name.clone()));
    assert_eq!(
        bindings[1].action,
        Action::ToggleWorkspaceSubscription(name)
    );
    profile.prepare().unwrap();
}

#[test]
fn tag_bindings_require_only_a_valid_name_without_quoting_private_values() {
    let oversized = format!("name='private{}'", "x".repeat(58));
    for action in ["toggle-window-tag", "toggle-workspace-subscription"] {
        for fields in [
            "",
            "name=''",
            "name='private studio'",
            "name='private/studio'",
            "name='privateé'",
            &oversized,
            "name='private'\ncommand=[]",
            "name='private'\ncommand=['foot']",
            "name='private'\nworkspace=1",
        ] {
            let text =
                format!("version=1\n[[keyboard.bindings]]\ncode=49\naction='{action}'\n{fields}");
            let error = parse(text.as_bytes(), Policy::DesktopReload).err().unwrap();
            assert!(!error.to_string().contains("private"), "{error}");
        }
    }
}

#[test]
fn named_scratchpad_aliases_preserve_literal_commands_across_binding_lists() {
    let text = r#"
        version = 1
        [keyboard]
        bindings = [
            { code = 12, action = "stash" },
            { code = 13, action = "toggle-scratchpad" },
            { code = 49, action = "scratchpad", name = "Notes_1.x-y", command = ["foot", "", "$HOME"] },
        ]
        [[keyboard.extra_bindings]]
        symbol = "n"
        modifiers = ["super"]
        action = "scratchpad"
        name = "Notes_1.x-y"
        command = ["foot", "", "$HOME"]
    "#;
    let file: File = toml::from_str(text).unwrap();
    let bindings = file.keyboard.resolve(true).unwrap().bindings.unwrap();
    assert_eq!(bindings[2].action, bindings[3].action);
    let Action::Scratchpad { name, command } = &bindings[3].action else {
        panic!("expected a named scratchpad");
    };
    assert_eq!(&**name, "Notes_1.x-y");
    assert_eq!(&**command, ["foot", "", "$HOME"]);

    let conflict = text.replacen("\"\", ", "", 1);
    let distinct = conflict.replacen("Notes_1.x-y", "notes_1.x-y", 1);
    for policy in [Policy::DesktopLogin, Policy::DesktopReload] {
        parse(text.as_bytes(), policy).unwrap();
        assert!(parse(conflict.as_bytes(), policy).is_err());
        parse(distinct.as_bytes(), policy).unwrap();
    }
}

#[test]
fn named_scratchpads_require_a_name_command_and_fresh_press() {
    for fields in [
        "command=['foot']",
        "name='notes'",
        "name='bad/name'\ncommand=['foot']",
        "name='notes'\ncommand=[]",
        "name='notes'\ncommand=[' ']",
        "name='notes'\ncommand=['foot']\ntrigger='release'",
        "name='notes'\ncommand=['foot']\ntrigger='repeat'",
    ] {
        let text = format!(
            "version=1\n[[keyboard.extra_bindings]]\ncode=49\naction='scratchpad'\n{fields}"
        );
        assert!(
            parse(text.as_bytes(), Policy::DesktopLogin).is_err(),
            "accepted {fields}"
        );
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
        ("", "code=59\nmodifiers=['super']"),
        ("", "symbol='F1'\nmodifiers=['super']"),
        ("", "code=20\nmodifiers=['super']"),
        ("", "symbol='t'\nmodifiers=['super']"),
        ("", "code=20\nmodifiers=['super','shift']"),
        ("", "symbol='t'\nmodifiers=['shift','super']"),
        ("", "code=33\nmodifiers=['super']"),
        ("", "code=33\nmodifiers=['super','shift']"),
        ("", "symbol='f'\nmodifiers=['shift','super']"),
        ("", "symbol='g'\nmodifiers=['super']"),
        ("", "code=48\nmodifiers=['super']"),
        ("", "symbol='b'\nmodifiers=['super']"),
        ("", "code=48\nmodifiers=['super','shift']"),
        ("", "symbol='b'\nmodifiers=['shift','super']"),
        ("", "code=48\nmodifiers=['super','ctrl']"),
        ("", "symbol='b'\nmodifiers=['ctrl','super']"),
        ("", "code=26\nmodifiers=['super']"),
        ("", "code=27\nmodifiers=['super']"),
        ("", "symbol='bracketleft'\nmodifiers=['super']"),
        ("", "symbol='bracketright'\nmodifiers=['super']"),
        // The same two physical keys on German.
        ("", "symbol='udiaeresis'\nmodifiers=['super']"),
        ("", "symbol='plus'\nmodifiers=['super']"),
        ("", "code=15\nmodifiers=['super']"),
        ("", "symbol='Tab'\nmodifiers=['super']"),
        ("", "symbol='Tab'\nmodifiers=['alt']"),
        ("", "code=15\nmodifiers=['ctrl','alt','shift']"),
        ("", "code=15\nmodifiers=['super','alt']"),
        ("", "code=41\nmodifiers=['alt','shift']"),
        ("", "code=19\nmodifiers=['super']"),
        ("", "symbol='r'\nmodifiers=['super']"),
        ("", "code=17\nmodifiers=['super']"),
        ("", "symbol='w'\nmodifiers=['super']"),
        // Physical W on US is Z on French AZERTY.
        ("", "symbol='z'\nmodifiers=['super']"),
        ("", "code=19\nmodifiers=['super','shift']"),
        ("", "symbol='r'\nmodifiers=['shift','super']"),
        ("", "code=19\nmodifiers=['super','ctrl']"),
        ("", "symbol='r'\nmodifiers=['ctrl','super']"),
        ("", "symbol='m'\nmodifiers=['super']"),
        ("", "code=47\nmodifiers=['super']"),
        ("", "symbol='v'\nmodifiers=['super']"),
        ("", "code=50\nmodifiers=['super','shift']"),
        ("", "code=35\nmodifiers=['super']"),
        ("", "code=35\nmodifiers=['super','shift']"),
        ("", "code=12\nmodifiers=['super']"),
        ("", "symbol='minus'\nmodifiers=['super']"),
        ("", "code=12\nmodifiers=['super','shift']"),
        ("", "symbol='minus'\nmodifiers=['shift','super']"),
        ("", "code=12\nmodifiers=['super','ctrl']"),
        ("", "symbol='minus'\nmodifiers=['ctrl','super']"),
        // Physical M on US produces a comma on French AZERTY.
        ("", "symbol='comma'\nmodifiers=['super']"),
        ("", "symbol='comma'\nmodifiers=['super','shift']"),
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
        "code=33\naction='toggle-sticky'\nname='studio'",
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
        "'shortcut-help'",
        "'overview'\nlabel='Show windows'",
        "'close'",
        "'quit'",
        "'spawn'\ncommand=['foot']",
        "'toggle-layout'",
        "'toggle-vertical'",
        "'toggle-grid'",
        "'toggle-monocle'",
        "'toggle-deck'",
        "'toggle-split'",
        "'rotate-split'",
        "'cycle-split'",
        "'increase-master-count'",
        "'decrease-master-count'",
        "'cycle-master-width'",
        "'stack-left'",
        "'unstack'",
        "'toggle-tabs'",
        "'cycle-width'",
        "'toggle-fit'",
        "'cycle-height'",
        "'reset-height'",
        "'toggle-presentation'",
        "'zoom-in'",
        "'zoom-out'",
        "'reset-zoom'",
        "'toggle-floating'",
        "'toggle-always-on-top'",
        "'toggle-sticky'",
        "'toggle-window-tag'\nname='studio'",
        "'toggle-workspace-subscription'\nname='studio'",
        "'toggle-maximized'",
        "'toggle-fullscreen'",
        "'toggle-simulated-fullscreen'",
        "'restore-minimized'",
        "'screenshot'",
        "'screenshot-output'",
        "'screenshot-window'",
        "'toggle-scratch-workspace'",
        "'previous-workspace'",
        "'next-workspace'",
        "'move-to-previous-workspace'",
        "'move-to-next-workspace'",
    ] {
        let mut text = format!("version=1\n[[keyboard.bindings]]\ncode=33\naction={action}");
        if action == "'zoom-in'" {
            assert!(parse(text.as_bytes(), Policy::DesktopLogin).is_err());
            text.push_str("\n[[keyboard.bindings]]\ncode=34\naction='zoom-out'");
        }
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
fn numbered_bindings_require_one_positive_position_and_an_immediate_move() {
    for action in [
        "focus-workspace",
        "move-to-workspace",
        "move-column-to-workspace",
    ] {
        let config = format!(
            "version=1\n[[keyboard.bindings]]\ncode=3\nmodifiers=['super']\naction='{action}'\n"
        );
        let numbered = format!("{config}workspace=2\n");
        parse(numbered.as_bytes(), Policy::DesktopLogin).unwrap();
        assert!(parse(numbered.as_bytes(), Policy::Native).is_err());
        for bad in [
            "",
            "workspace=0",
            "workspace=-1",
            "workspace=65536",
            "workspace='2'",
        ] {
            assert!(
                parse(format!("{config}{bad}").as_bytes(), Policy::DesktopLogin).is_err(),
                "{action}: {bad}"
            );
        }
        if action != "focus-workspace" {
            for trigger in ["release", "repeat"] {
                let text = format!("{numbered}trigger='{trigger}'");
                assert!(parse(text.as_bytes(), Policy::DesktopLogin).is_err());
            }
        }
    }
    assert!(
        parse(
            b"version=1\nkeyboard.bindings=[{code=3, action='next-workspace', workspace=2}]",
            Policy::DesktopLogin
        )
        .is_err()
    );
}

#[test]
fn desktop_press_actions_reject_release_and_repeat() {
    for action in [
        "shortcut-help",
        "move-column-left",
        "move-column-right",
        "move-column-to-first",
        "move-column-to-last",
        "move-window-up-or-to-previous-workspace",
        "move-window-down-or-to-next-workspace",
        "center-column",
        "center-visible-columns",
        "decrease-column-width",
        "increase-column-width",
        "decrease-window-height",
        "increase-window-height",
        "consume-or-expel-left",
        "consume-or-expel-right",
        "move-column-to-previous-workspace",
        "move-column-to-next-workspace",
        "move-workspace-up",
        "move-workspace-down",
        "toggle-scratch-workspace",
        "toggle-vertical",
        "toggle-grid",
        "toggle-monocle",
        "toggle-deck",
        "toggle-split",
        "rotate-split",
        "cycle-split",
        "increase-master-count",
        "decrease-master-count",
        "cycle-master-width",
        "stack-left",
        "unstack",
        "toggle-tabs",
        "cycle-width",
        "toggle-fit",
        "cycle-height",
        "reset-height",
        "toggle-presentation",
        "zoom-in",
        "zoom-out",
        "reset-zoom",
        "toggle-floating",
        "toggle-always-on-top",
        "toggle-sticky",
        "toggle-maximized",
        "toggle-fullscreen",
        "toggle-simulated-fullscreen",
        "minimize",
        "restore-minimized",
        "stash",
        "toggle-scratchpad",
        "cycle-scratchpad",
        "screenshot",
        "screenshot-output",
        "screenshot-window",
    ] {
        for list in ["bindings", "extra_bindings"] {
            let extra = match (list, action) {
                ("bindings", "zoom-in") => {
                    "keyboard.extra_bindings=[{code=50, action='reset-zoom'}]"
                }
                ("extra_bindings", "zoom-in") => {
                    "keyboard.bindings=[{code=50, action='reset-zoom'}]"
                }
                ("bindings", "minimize") => {
                    "keyboard.extra_bindings=[{code=50, action='restore-minimized'}]"
                }
                ("bindings", "stash" | "toggle-scratchpad" | "cycle-scratchpad") => {
                    "keyboard.extra_bindings=[{code=49, action='stash'}, {code=50, \
                     action='toggle-scratchpad'}]"
                }
                _ => "",
            };
            for trigger in ["release", "repeat"] {
                let binding = format!("code=33, action='{action}', trigger='{trigger}'");
                let text = format!("version=1\n{extra}\nkeyboard.{list}=[{{{binding}}}]");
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
        "'shortcut-help'\ncommand=['foot']",
        "'shortcut-help'\nname='notes'",
        "'toggle-scratch-workspace'\nname='notes'",
        "'toggle-scratch-workspace'\napp_id='notes'",
        "'toggle-scratch-workspace'\ncommand=['foot']",
        "'toggle-scratch-workspace'\nworkspace=2",
        "'zoom-in'\nname='display'",
        "'zoom-out'\napp_id='notes'",
        "'reset-zoom'\ncommand=['foot']",
        "'zoom-in'\nworkspace=2",
        "'zoom-out'\nscale=2",
        "'spawn'",
        "'spawn'\ncommand='foot -e tool'",
        "'spawn'\ncommand=[]",
        "'spawn'\ncommand=['  ', 'foot']",
        r#"'spawn'
command=['foot', "a\u0000b"]"#,
        "'spawn'\ncommand=['foot']\ntrigger='repeat'",
        "'spawn'\ncommand=['foot']\nname='notes'",
        "'overview'\nname='notes'",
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
fn desktop_rejects_hooks_before_asset_loading() {
    for (setting, reason) in [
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
            "[[keyboard.bindings]]\ncode=33\naction='zoom-in'\ncommand=['foot']",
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
