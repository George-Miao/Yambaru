use std::io;
use std::time::Instant;

use smithay::input::keyboard::ModifiersState;

use super::super::{shifted, shortcut as logo};
use super::{
    Action, Binding, DESKTOP, Gate, Key, Masks, OPEN, Profile, Route, Scope, Trigger, keys, profile,
};

const APP: &str = "org.example.Private-App_1";
const NAME: &str = "talk";

fn action(app_id: &str, name: &str) -> Action {
    Action::GlobalShortcut {
        app_id: app_id.into(),
        name: name.into(),
    }
}

fn reject(config: Profile) {
    let error = config.prepare().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(!error.to_string().contains(APP));
    assert!(!error.to_string().contains(NAME));
}

#[test]
fn trigger_covers_each_layout_and_exact_pair_without_disclosing_labels() {
    let config = profile(vec![
        Binding {
            label: Some("Private label".into()),
            ..shifted(21, action(APP, NAME))
        },
        logo(30, action("org.example.Other", NAME)),
        logo(31, action(APP, "mute")),
    ]);
    let debug = format!("{config:?}");
    for private in [APP, NAME, "Private label"] {
        assert!(!debug.contains(private));
    }
    let mut keys = keys(config);
    assert_eq!(
        keys.global_trigger(APP, NAME).as_deref(),
        Some("Layout 1: Super+Shift+Y; Layout 2: Super+Shift+Z")
    );
    assert_eq!(keys.global_trigger(APP, "mute").as_deref(), Some("Super+S"));
    assert_eq!(
        keys.global_trigger("org.example.Other", NAME).as_deref(),
        Some("Super+A")
    );
    assert_eq!(keys.global_trigger("org.example.Other", "mute"), None);
    assert_eq!(keys.global_trigger(APP, "Talk"), None);
    assert_eq!(keys.guide(0).row(1).unwrap().title, "Global shortcut");

    keys.install(
        profile(vec![logo(32, Action::StopGlobalShortcuts)])
            .prepare()
            .unwrap(),
    );
    keys.apply(true, Masks::default());
    assert_eq!(keys.global_trigger(APP, NAME), None);
}

#[test]
fn stop_coverage_is_independent_of_sharing_and_configured_pairs() {
    let desktop = Profile::desktop().prepare().unwrap();
    assert!(desktop.can_stop_sharing());
    assert!(!desktop.has_global_shortcuts());
    assert!(!desktop.can_stop_global_shortcuts());
    let stop = |symbol: &str| Binding {
        key: Key::Symbol(symbol.into()),
        ..logo(31, Action::StopGlobalShortcuts)
    };
    for binding in [stop("udiaeresis"), logo(30, action(APP, NAME))] {
        let partial = profile(vec![binding]).prepare().unwrap();
        assert!(partial.has_global_shortcuts());
        assert!(!partial.can_stop_global_shortcuts());
    }
    let both = profile(vec![stop("udiaeresis"), stop("semicolon")])
        .prepare()
        .unwrap();
    assert!(both.has_global_shortcuts());
    assert!(both.can_stop_global_shortcuts());
    assert!(!both.can_stop_sharing());
}

#[test]
fn rejects_ambiguous_invalid_or_unreachable_grants() {
    for invalid in [
        action("", NAME),
        action("org.example/other", NAME),
        action(&"a".repeat(256), NAME),
        action(APP, ""),
        action(APP, "tälk"),
        action(APP, &"a".repeat(65)),
    ] {
        reject(profile(vec![logo(30, invalid)]));
    }
    let binding = logo(30, action(APP, NAME));
    reject(profile(vec![binding.clone(), logo(31, action(APP, NAME))]));
    reject(profile(vec![Binding {
        modifiers: Default::default(),
        ..binding.clone()
    }]));
    reject(profile(vec![Binding {
        key: Key::Symbol("udiaeresis".into()),
        ..binding.clone()
    }]));
    reject(Profile {
        options: vec!["altwin:alt_win".into()],
        ..profile(vec![binding])
    });
}

#[test]
fn grants_and_revocation_require_immediate_base_presses() {
    for action in [action(APP, NAME), Action::StopGlobalShortcuts] {
        let binding = logo(30, action);
        for (trigger, cooldown_ms) in [
            (Trigger::Release, 0),
            (Trigger::Repeat, 0),
            (Trigger::Press, 1),
        ] {
            reject(profile(vec![Binding {
                trigger,
                cooldown_ms,
                ..binding.clone()
            }]));
        }
        reject(Profile {
            modes: [("Test".into(), vec![binding])].into(),
            ..profile(vec![logo(32, Action::EnterMode("Test".into()))])
        });
    }
}

#[test]
fn only_revocation_crosses_desktop_grabs_and_both_edges_keep_their_owner() {
    let global = action(APP, NAME);
    let stop = Action::StopGlobalShortcuts;
    let mut keys = keys(profile(vec![
        logo(30, global.clone()),
        logo(31, stop.clone()),
    ]));
    let now = Instant::now();
    let mods = ModifiersState {
        logo: true,
        ..Default::default()
    };
    for (gate, ordinary, protective) in [
        (DESKTOP, Route::Fire(global), Route::Fire(stop.clone())),
        (
            Gate::Guarded(Scope::Desktop),
            Route::Consume,
            Route::Fire(stop.clone()),
        ),
        (
            Gate::BlockedDesktop,
            Route::Consume,
            Route::Fire(stop.clone()),
        ),
        (Gate::Scratchpad, Route::Consume, Route::Fire(stop.clone())),
        (Gate::InhibitedDesktop, Route::Forward, Route::Fire(stop)),
        (Gate::Locker, Route::Forward, Route::Forward),
        (Gate::Block, Route::Consume, Route::Consume),
        (OPEN, Route::Forward, Route::Forward),
    ] {
        for (code, down) in [(30, ordinary), (31, protective)] {
            let up = if down == Route::Forward {
                Route::Forward
            } else {
                Route::Consume
            };
            assert_eq!(keys.press(1, code, gate, mods, None, now), down);
            assert_eq!(keys.deadline(), None);
            assert_eq!(keys.release(2, code, false, DESKTOP, now), Route::Consume);
            assert!(!keys.accepts(1, code, true));
            assert_eq!(keys.release(1, code, false, DESKTOP, now), up);
            assert!(keys.accepts(1, code, true));
        }
    }
}

#[test]
fn a_modifier_held_across_modal_exit_cannot_complete_or_hide_an_extra_chord() {
    let mut keys = keys(profile(vec![logo(21, action(APP, NAME))]));
    let time = Instant::now();
    for (modifier, logo, expected) in [(56, true, Route::Consume), (125, false, Route::Forward)] {
        let mods = ModifiersState {
            logo,
            ..Default::default()
        };
        assert_eq!(
            keys.press(
                1,
                modifier,
                Gate::BlockedDesktop,
                Default::default(),
                None,
                time
            ),
            Route::Consume
        );
        assert_eq!(keys.press(1, 21, DESKTOP, mods, None, time), expected);
        assert_eq!(keys.release(1, 21, false, DESKTOP, time), expected);
        assert_eq!(
            keys.release(1, modifier, false, DESKTOP, time),
            Route::Consume
        );
    }
    let mods = ModifiersState {
        logo: true,
        ..Default::default()
    };
    assert_eq!(
        keys.press(1, 21, DESKTOP, mods, None, time),
        Route::Fire(action(APP, NAME))
    );
}
