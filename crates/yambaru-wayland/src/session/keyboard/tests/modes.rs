use std::io;
use std::time::Instant;

use smithay::input::keyboard::ModifiersState;
use yambaru_core::scene::WindowScope;

use super::super::{Guide, shortcut as logo};
use super::{
    Action, Binding, DESKTOP, Gate, Key, Keys, Masks, Modifiers, OPEN, Profile, Route, SUPER,
    Scope, Trigger, keys, profile, scratchpad, shortcut,
};

fn enter(name: &str) -> Action {
    Action::EnterMode(name.into())
}

fn press(code: u32, action: Action) -> Binding {
    Binding {
        action,
        ..shortcut(Key::Code(code), Trigger::Press)
    }
}

fn symbol(name: &str, action: Action) -> Binding {
    Binding {
        action,
        ..shortcut(Key::Symbol(name.into()), Trigger::Press)
    }
}

fn arrange(entries: Vec<Binding>) -> Profile {
    Profile {
        modes: [("Arrange".into(), entries)].into(),
        ..profile(vec![logo(32, enter("Arrange"))])
    }
}

fn reject(config: Profile) {
    let error = config.prepare().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(!error.to_string().contains("private"));
}

fn search(guide: &mut Guide, query: &str) {
    for ch in query.chars() {
        assert!(guide.input(30, Some(ch)));
    }
}

#[test]
fn reachable_cycles_and_nested_actions_follow_the_effective_layout() {
    let mut config = arrange(vec![
        symbol("y", Action::ToggleGrid),
        symbol("udiaeresis", enter("More")),
    ]);
    config.modes.insert(
        "More".into(),
        vec![
            symbol("y", enter("Arrange")),
            Binding {
                label: Some("Crop display".into()),
                ..press(34, Action::Screenshot)
            },
            press(31, Action::ToggleScratchWorkspace),
        ],
    );
    let keys = keys(config);
    let plain = Modifiers::default();
    for (group, y, z) in [(0, 21, 44), (1, 44, 21)] {
        let mode = keys.mode(group, "Arrange").unwrap();
        assert_eq!(mode.name(), "Arrange");
        assert_eq!(mode.action(y, plain), Some(Action::ToggleGrid));
        assert_eq!(mode.action(y, SUPER), None);
        assert_eq!(mode.action(z, plain), None);
        let guide = mode.guide();
        assert_eq!(guide.query(), "");
        assert_eq!(guide.row(0).unwrap().keys, "Y");
        let mut help = keys.guide(group);
        assert_eq!(help.row(0).unwrap().title, "Enter mode Arrange");
        let picker = (0..help.len()).any(|i| help.row(i).unwrap().mode == "Picker");
        if group == 0 {
            assert!(!picker);
            assert_eq!(guide.len(), 1);
            assert_eq!(mode.action(26, plain), None);
            assert!(keys.mode(group, "More").is_none());
            search(&mut help, "More");
            assert_eq!(help.len(), 0);
        } else {
            assert!(picker);
            assert_eq!(guide.row(1).unwrap().title, "Enter mode More");
            assert_eq!(mode.action(26, plain), Some(enter("More")));
            let more = keys.mode(group, "More").unwrap();
            assert_eq!(more.action(y, plain), Some(enter("Arrange")));
            assert_eq!(more.action(34, plain), Some(Action::Screenshot));
            assert_eq!(more.guide().row(1).unwrap().title, "Crop display");
            assert_eq!(more.action(31, plain), Some(Action::ToggleScratchWorkspace));
            assert_eq!(
                more.guide().row(2).unwrap().title,
                "Toggle scratch workspace"
            );
            search(&mut help, "more crop");
            assert_eq!(help.len(), 1);
            assert_eq!(help.row(0).unwrap().keys, "G");
            assert_eq!(help.row(0).unwrap().mode, "Mode");
        }
    }
    assert!(keys.mode(0, "arrange").is_none());
    assert!(keys.mode(2, "Arrange").is_none());
}

#[test]
fn vt_reservation_rejects_physical_and_symbolic_bindings_before_cataloguing() {
    let chord = |key, action| Binding {
        action,
        modifiers: Modifiers {
            ctrl: true,
            alt: true,
            ..Modifiers::default()
        },
        ..shortcut(key, Trigger::Press)
    };
    for (key, action) in [
        (Key::Code(59), Action::StopSharing),
        (Key::Symbol("F7".into()), Action::StopGlobalShortcuts),
        (Key::Code(68), Action::RestoreMinimized),
        (Key::Symbol("F11".into()), Action::Lock),
        (Key::Code(88), Action::NextLayout),
    ] {
        reject(profile(vec![chord(key, action)]));
    }
    reject(arrange(vec![chord(Key::Code(87), Action::ToggleGrid)]));
    let mut shifted = chord(Key::Code(65), Action::StopSharing);
    shifted.modifiers.shift = true;
    assert!(profile(vec![shifted]).prepare().unwrap().can_stop_sharing());
    let mut logo = chord(Key::Symbol("F11".into()), Action::ToggleGrid);
    logo.modifiers.logo = true;
    assert!(keys(arrange(vec![logo])).mode(0, "Arrange").is_some());
}

#[test]
fn every_prefix_needs_a_target_and_a_usable_table_in_the_same_group() {
    reject(profile(vec![logo(32, enter("private"))]));
    reject(arrange(vec![press(34, enter("arrange"))]));
    let mut orphan = arrange(vec![press(34, Action::ToggleGrid)]);
    orphan.modes.insert("A".into(), vec![press(34, enter("B"))]);
    orphan.modes.insert("B".into(), vec![press(34, enter("A"))]);
    reject(orphan);

    let mut chain = arrange(vec![press(34, enter("More"))]);
    chain.modes.insert(
        "More".into(),
        vec![symbol("udiaeresis", Action::ToggleGrid)],
    );
    reject(chain.clone());
    chain.bindings = Some(vec![symbol("udiaeresis", enter("Arrange"))]);
    let keys = keys(chain.clone());
    assert!(keys.mode(0, "Arrange").is_none());
    assert!(keys.mode(1, "More").is_some());
    chain
        .modes
        .get_mut("More")
        .unwrap()
        .push(symbol("semicolon", Action::Close));
    reject(chain);
}

#[test]
fn mode_limits_apply_to_reachable_definitions_and_distinct_chords() {
    let config = |name: &str, count: u32| {
        let entries = (0..count)
            .map(|i| Binding {
                modifiers: Modifiers {
                    ctrl: i & 1 != 0,
                    alt: i & 2 != 0,
                    shift: i & 4 != 0,
                    logo: false,
                },
                ..press(16 + i / 8, Action::ToggleGrid)
            })
            .collect();
        Profile {
            modes: [(name.into(), entries)].into(),
            ..profile(vec![logo(32, enter(name))])
        }
    };
    for name in ["", "a b", "private.name", "é", &"a".repeat(33)] {
        reject(config(name, 1));
    }
    reject(config("A", 0));
    reject(config("A", 65));
    let name = "A9-_".repeat(8);
    let mut chain = config(&name, 64);
    let mut next = name.clone();
    for i in 1..=31 {
        let current = i.to_string();
        chain
            .modes
            .insert(current.clone(), vec![press(34, enter(&next))]);
        next = current;
    }
    chain.bindings = Some(vec![logo(32, enter(&next))]);
    assert_eq!(
        keys(chain.clone()).mode(0, &name).unwrap().guide().len(),
        64
    );
    chain
        .modes
        .insert("32".into(), vec![press(34, enter(&next))]);
    chain.bindings = Some(vec![logo(32, enter("32"))]);
    reject(chain);
}

#[test]
fn aliases_conflict_within_a_table_and_cannot_take_global_protection() {
    let z = symbol("z", Action::Close);
    reject(arrange(vec![press(21, Action::ToggleGrid), z.clone()]));
    for action in [
        Action::Lock,
        Action::StopSharing,
        Action::StopGlobalShortcuts,
    ] {
        let mut config = arrange(vec![z.clone()]);
        config.bindings.as_mut().unwrap().push(press(21, action));
        reject(config);
    }
    let mut config = arrange(vec![z, press(38, Action::StopSharing)]);
    config
        .bindings
        .as_mut()
        .unwrap()
        .push(logo(21, Action::Lock));
    assert!(!config.prepare().unwrap().can_stop_sharing());
}

#[test]
fn only_fresh_presses_can_open_or_select_and_modal_controls_are_reserved() {
    for (trigger, cooldown_ms) in [
        (Trigger::Repeat, 0),
        (Trigger::Release, 0),
        (Trigger::Press, 1),
    ] {
        let entry = press(34, Action::NextLayout);
        reject(arrange(vec![Binding {
            trigger,
            cooldown_ms,
            ..entry.clone()
        }]));
        let mut config = arrange(vec![entry]);
        config.bindings = Some(vec![Binding {
            trigger,
            cooldown_ms,
            ..logo(32, enter("Arrange"))
        }]);
        reject(config);
    }
    for code in [1, 88, 104, 109, 42] {
        reject(arrange(vec![press(code, Action::Close)]));
    }
    reject(arrange(vec![symbol("Escape", Action::Close)]));
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    reject(arrange(vec![Binding {
        modifiers: alt,
        ..press(15, Action::SwitchWindow(WindowScope::Global))
    }]));
    let mut config = arrange(vec![Binding {
        modifiers: alt,
        ..press(34, Action::ToggleGrid)
    }]);
    config.options.push("lv3:alt_switch".into());
    reject(config);
    let mut config = arrange(vec![press(34, Action::ToggleGrid)]);
    config.options.push("altwin:alt_win".into());
    reject(config);
}

#[test]
fn mode_actions_cannot_supply_their_own_recovery_chords() {
    let mut config = arrange(vec![
        press(35, Action::Minimize),
        press(19, Action::RestoreMinimized),
    ]);
    reject(config.clone());
    config
        .bindings
        .as_mut()
        .unwrap()
        .push(logo(19, Action::RestoreMinimized));
    assert!(config.prepare().unwrap().can_restore_minimized());

    let mut config = arrange(vec![
        press(31, Action::Stash),
        press(20, Action::ToggleScratchpad),
    ]);
    reject(config.clone());
    config
        .bindings
        .as_mut()
        .unwrap()
        .push(logo(31, Action::Stash));
    reject(config.clone());
    config
        .bindings
        .as_mut()
        .unwrap()
        .push(logo(20, Action::ToggleScratchpad));
    assert!(config.prepare().unwrap().can_recover_scratchpad());
}

#[test]
fn labels_are_private_and_commands_are_validated_but_never_listed() {
    let pad = scratchpad("private-name", &["private-program", "private-arg"]);
    let mut config = arrange(vec![
        press(30, pad.clone()),
        press(
            31,
            Action::Spawn(["private-program".into(), "private-arg".into()].into()),
        ),
        Binding {
            label: Some("Launch notes".into()),
            ..press(32, pad)
        },
    ]);
    config
        .bindings
        .as_mut()
        .unwrap()
        .extend([logo(31, Action::Stash), logo(20, Action::ToggleScratchpad)]);
    let entries = config.modes.remove("Arrange").unwrap();
    config.modes.insert("private-mode".into(), entries);
    config.bindings.as_mut().unwrap()[0] = Binding {
        label: Some("Open tools".into()),
        ..logo(32, enter("private-mode"))
    };
    let prepared = config.clone().prepare().unwrap();
    let debug = format!("{config:?} {prepared:?}");
    assert!(
        !debug.contains("private-")
            && !debug.contains("Launch notes")
            && !debug.contains("Open tools")
    );
    let mut keys = Keys::default();
    keys.install(prepared);
    keys.apply(true, Masks::default());
    let mut guide = keys.mode(0, "private-mode").unwrap().guide();
    assert_eq!(guide.row(0).unwrap().title, "Toggle named scratchpad");
    assert_eq!(guide.row(1).unwrap().title, "Run command");
    assert_eq!(guide.row(2).unwrap().title, "Launch notes");
    search(&mut guide, "private-");
    assert_eq!(guide.len(), 0);
    let mut help = keys.guide(0);
    assert_eq!(help.row(0).unwrap().title, "Open tools");
    search(&mut help, "private-program");
    assert_eq!(help.len(), 0);
    config
        .bindings
        .as_mut()
        .unwrap()
        .push(logo(33, scratchpad("private-name", &["other"])));
    reject(config);
    reject(arrange(vec![Binding {
        label: Some(" private".into()),
        ..press(34, Action::ToggleGrid)
    }]));
    reject(arrange(vec![press(34, Action::Spawn([" ".into()].into()))]));
}

#[test]
fn zoom_shortcuts_leave_no_bindings_or_unpaired_releases_after_reload() {
    let shortcuts = [
        (60, Action::ZoomIn, "Zoom in"),
        (61, Action::ZoomOut, "Zoom out"),
        (62, Action::ResetZoom, "Reset zoom"),
    ];
    let mut config = arrange(
        shortcuts
            .iter()
            .map(|(code, action, _)| press(*code, action.clone()))
            .collect(),
    );
    reject(config.clone()); // A mode alone cannot guarantee recovery.
    config.bindings.as_mut().unwrap().extend(
        shortcuts
            .iter()
            .map(|(code, action, _)| logo(*code, action.clone())),
    );
    let defaults = Profile {
        layouts: config.layouts.clone(),
        ..Profile::desktop()
    };
    let mut keys = keys(config);
    let mut help = keys.guide(0);
    search(&mut help, "zoom");
    let mode = keys.mode(0, "Arrange").unwrap();
    let now = Instant::now();
    let mods = ModifiersState {
        logo: true,
        ..Default::default()
    };
    for (index, (code, action, title)) in shortcuts.into_iter().enumerate() {
        assert_eq!(help.row(index).unwrap().title, title);
        assert_eq!(mode.guide().row(index).unwrap().title, title);
        assert_eq!(
            mode.action(code, Modifiers::default()),
            Some(action.clone())
        );
        for gate in [OPEN, Gate::InhibitedDesktop] {
            assert_eq!(keys.press(1, code, gate, mods, None, now), Route::Forward);
            assert_eq!(keys.release(1, code, false, DESKTOP, now), Route::Forward);
        }
        assert_eq!(
            keys.press(1, code, DESKTOP, mods, None, now),
            Route::Fire(action)
        );
    }
    keys.install(defaults.prepare().unwrap());
    keys.apply(true, Masks::default());
    let mut help = keys.guide(0);
    search(&mut help, "zoom");
    assert_eq!(help.len(), 0);
    assert!(keys.mode(0, "Arrange").is_none());
    for code in [60, 61, 62] {
        assert_eq!(
            keys.release(1, code, false, Gate::InhibitedDesktop, now),
            Route::Consume
        );
        assert_eq!(
            keys.press(1, code, DESKTOP, mods, None, now),
            Route::Forward
        );
        assert_eq!(keys.release(1, code, false, DESKTOP, now), Route::Forward);
    }
}

#[test]
fn desktop_prefix_pairs_and_base_cooldowns_survive_table_replacement() {
    let config = |action| {
        let mut config = arrange(vec![press(34, action)]);
        config.bindings.as_mut().unwrap().push(Binding {
            cooldown_ms: 500,
            ..press(34, Action::ToggleLayout)
        });
        config
    };
    let mut keys = keys(config(Action::ToggleGrid));
    let now = Instant::now();
    let mods = ModifiersState {
        logo: true,
        ..Default::default()
    };
    for gate in [OPEN, Gate::Open(Scope::Plain), Gate::InhibitedDesktop] {
        assert_eq!(keys.press(1, 32, gate, mods, None, now), Route::Forward);
        assert_eq!(keys.release(1, 32, false, DESKTOP, now), Route::Forward);
    }
    let plain = ModifiersState::default();
    assert_eq!(
        keys.press(1, 34, DESKTOP, plain, None, now),
        Route::Fire(Action::ToggleLayout)
    );
    assert_eq!(keys.release(1, 34, false, DESKTOP, now), Route::Consume);
    assert_eq!(
        keys.press(1, 32, DESKTOP, mods, None, now),
        Route::Fire(enter("Arrange"))
    );
    keys.install(config(Action::Close).prepare().unwrap());
    let action = |keys: &Keys| {
        keys.mode(0, "Arrange")
            .unwrap()
            .action(34, Modifiers::default())
    };
    assert_eq!(action(&keys), Some(Action::ToggleGrid));
    keys.apply(true, Masks::default());
    assert_eq!(action(&keys), Some(Action::Close));
    assert_eq!(keys.release(1, 32, false, DESKTOP, now), Route::Consume);
    assert_eq!(keys.press(1, 34, DESKTOP, plain, None, now), Route::Consume);
}
