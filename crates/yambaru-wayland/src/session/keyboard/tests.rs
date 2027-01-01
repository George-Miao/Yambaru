use std::convert::Infallible;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::backend::input::KeyState;
use smithay::input::keyboard::{Layout, ModifiersState, xkb};
use smithay::reexports::wayland_server::ListeningSocket;
use yambaru_core::scene::WindowScope;

use super::{
    Action, Binding, Gate, Key, Masks, Memory, Modifiers, Policy, Profile, Request, Route, SUPER,
    Scope, Trigger,
};
use crate::session::{Session, Target, TestInput};

mod assist;
mod catalog;
mod globals;
mod modes;
mod terminal;

const OPEN: Gate = Gate::Open(Scope::Workspace);
const DESKTOP: Gate = Gate::Open(Scope::Desktop);
type Keys = Policy<Infallible>;

fn shortcut(key: Key, trigger: Trigger) -> Binding {
    Binding {
        key,
        modifiers: Modifiers::default(),
        action: Action::NextLayout,
        trigger,
        cooldown_ms: 0,
        label: None,
    }
}

fn profile(bindings: Vec<Binding>) -> Profile {
    Profile {
        layouts: vec!["us".into(), "de".into()],
        bindings: Some(bindings),
        ..Profile::default()
    }
}

fn scratchpad(name: &str, command: &[&str]) -> Action {
    Action::Scratchpad {
        name: name.into(),
        command: command.iter().map(|arg| String::from(*arg)).collect(),
    }
}

fn keys(profile: Profile) -> Keys {
    let mut keys = Keys::default();
    keys.install(profile.prepare().unwrap());
    keys.apply(true, Masks::default()).unwrap();
    keys
}

#[test]
fn rejects_ignored_names_bad_variants_and_ambiguous_level_zero() {
    let us = || profile(Vec::new());
    for rejected in [
        Profile {
            rules: Some("../evdev".into()),
            ..us()
        },
        Profile {
            model: Some("not-a-model".into()),
            ..us()
        },
        Profile {
            layouts: vec!["us,de".into()],
            ..us()
        },
        Profile {
            layouts: vec!["us\0de".into()],
            ..us()
        },
        Profile {
            variants: vec!["intl".into()],
            ..us()
        },
        Profile {
            variants: vec!["nodeadkeys".into(), "".into()],
            ..us()
        },
        Profile {
            options: vec!["grp:not_real".into()],
            ..us()
        },
        Profile {
            options: vec!["grp".into()],
            ..us()
        },
        Profile {
            repeat_delay_ms: 0,
            ..us()
        },
        Profile {
            repeat_rate_hz: 101,
            ..us()
        },
        profile(vec![shortcut(Key::Symbol("z\0".into()), Trigger::Press)]),
        profile(vec![shortcut(Key::Code(88), Trigger::Press)]),
        profile(vec![shortcut(Key::Code(42), Trigger::Press)]),
        profile(vec![Binding {
            modifiers: SUPER,
            ..shortcut(Key::Symbol("Escape".into()), Trigger::Press)
        }]),
        // Physical Y is a symbolic z only in the second group.
        profile(vec![
            shortcut(Key::Code(21), Trigger::Press),
            shortcut(Key::Symbol("z".into()), Trigger::Release),
        ]),
    ] {
        assert!(rejected.clone().prepare().is_err(), "accepted {rejected:?}");
    }
    let valid = Profile {
        rules: Some("evdev".into()),
        model: Some("pc105".into()),
        variants: vec!["intl".into(), "nodeadkeys".into()],
        options: vec!["grp:alt_shift_toggle".into()],
        ..us()
    };
    let prepared = valid.prepare().unwrap();
    assert!(prepared.names[0].contains("English"));
    assert!(prepared.names[1].contains("German"));
}

#[test]
fn real_xkb_group_changes_follow_root_identity_and_not_app_or_focus_order() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("keyboard")).unwrap();
    let mut session = Session::new(listener, Target::Headless, || {}).unwrap();
    let state = &mut session.state;
    let keyboard = state.keyboard.clone();
    let mut keys = keyboard.with_xkb_state(state, |ctx| Keys::new(&ctx));
    keys.install(Profile::default().prepare().unwrap());
    assert!(
        keys.apply(true, keyboard.with_xkb_state(state, Masks::read))
            .is_none(),
        "omitted map must not be resent"
    );
    let config = Profile {
        memory: Memory::PerWindow,
        options: vec!["grp:caps_toggle".into()],
        num_lock: Some(true),
        ..profile(vec![shortcut(Key::Symbol("z".into()), Trigger::Press)])
    };
    keys.install(config.clone().prepare().unwrap());
    keys.apply(true, keyboard.with_xkb_state(state, Masks::read))
        .unwrap()
        .apply(state);
    assert!(keyboard.modifier_state().num_lock);
    assert_eq!(keys.focus(Some(4), keyboard.modifier_state()), None);
    for edge in [KeyState::Pressed, KeyState::Released] {
        keyboard.input_intercept(state, (58u32 + 8).into(), edge, |_, _, _| ());
        keys.focus(Some(4), keyboard.modifier_state());
    }
    assert_eq!(keys.status().group, 1);
    assert_eq!(keys.status().name, "German");
    let now = Instant::now();
    assert_eq!(
        keys.press(1, 21, OPEN, keyboard.modifier_state(), None, now),
        Route::Fire(Action::NextLayout)
    );
    assert_eq!(keys.release(1, 21, false, OPEN, now), Route::Consume);
    for (root, group) in [(5, 0), (4, 1)] {
        let target = keys.focus(Some(root), keyboard.modifier_state()).unwrap();
        assert_eq!(target, Layout(group));
        keyboard.with_xkb_state(state, |mut ctx| ctx.set_layout(target));
        keys.focus(Some(root), keyboard.modifier_state());
    }
    for edge in [KeyState::Pressed, KeyState::Released] {
        keyboard.input_intercept(state, (69u32 + 8).into(), edge, |_, _, _| ());
    }
    assert!(!keyboard.modifier_state().num_lock);
    keys.install(config.prepare().unwrap());
    assert!(
        keys.apply(true, keyboard.with_xkb_state(state, Masks::read))
            .is_none()
    );
    assert_eq!(keys.status().group, 1);
    assert!(!keyboard.modifier_state().num_lock);
    keys.forget(4);
    assert_eq!(
        keys.focus(Some(4), keyboard.modifier_state()),
        Some(Layout(0))
    );
}

#[test]
fn changing_num_lock_waits_for_the_one_shot_altgr_symbol() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("latch")).unwrap();
    let mut session = Session::new(listener, Target::Headless, || {}).unwrap();
    let state = &mut session.state;
    let keyboard = state.keyboard.clone();
    let mut keys = keyboard.with_xkb_state(state, |ctx| Keys::new(&ctx));
    let mut config = Profile {
        variants: vec!["intl".into(), String::new()],
        options: vec!["lv3:caps_switch_latch".into(), "lv3:ralt_switch".into()],
        ..profile(vec![])
    };
    keys.install(config.clone().prepare().unwrap());
    keys.apply(true, keyboard.with_xkb_state(state, Masks::read))
        .unwrap()
        .apply(state);
    for (code, edge) in [
        (100u32, KeyState::Pressed),
        (58, KeyState::Pressed),
        (58, KeyState::Released),
        (100, KeyState::Released),
    ] {
        keyboard.input_intercept(state, (code + 8).into(), edge, |_, _, _| ());
    }
    assert!(keyboard.pressed_keys().is_empty());
    let armed = keyboard.modifier_state().serialized;
    assert_eq!(armed.depressed, 0);
    assert_ne!(armed.latched, 0);
    config.num_lock = Some(true);
    keys.install(config.prepare().unwrap());
    assert!(
        keys.apply(true, keyboard.with_xkb_state(state, Masks::read))
            .is_none()
    );
    assert!(keys.pending());
    assert!(!keyboard.modifier_state().num_lock);

    let e = (18u32 + 8).into();
    for expected in ['é', 'e'] {
        let symbol = keyboard.with_xkb_state(state, |ctx| {
            let keyboard = ctx.xkb().lock().unwrap();
            // SAFETY: no XKB reference escapes the locked callback.
            unsafe { keyboard.state() }.key_get_one_sym(e).key_char()
        });
        assert_eq!(symbol, Some(expected));
        for edge in [KeyState::Pressed, KeyState::Released] {
            keyboard.input_intercept(state, e, edge, |_, _, _| ());
        }
        if let Some(update) = keys.apply(true, keyboard.with_xkb_state(state, Masks::read)) {
            update.apply(state);
        }
        let mods = keyboard.modifier_state();
        assert!(mods.num_lock);
        assert_eq!(mods.serialized.depressed, 0);
        assert_eq!(mods.serialized.latched, 0);
        assert!(!keys.pending());
    }
}

#[test]
fn original_commands_and_forwarded_keys_survive_reload_and_revocation() {
    let now = Instant::now();
    let release = shortcut(Key::Code(30), Trigger::Release);
    let mut keys = keys(profile(vec![release.clone()]));
    assert_eq!(
        keys.press(8, 30, OPEN, Default::default(), None, now),
        Route::Consume
    );
    assert!(!keys.accepts(9, 30, true));
    assert!(!keys.accepts(9, 30, false));
    assert_eq!(keys.first_held(), Some((8, 30)));
    keys.revoke(9, 30);
    keys.install(profile(vec![]).prepare().unwrap());
    assert!(keys.apply(true, Masks::default()).is_none());
    let Route::Release(intent) = keys.release(8, 30, false, OPEN, now) else {
        panic!("lost the release binding held across reload");
    };
    assert_eq!(intent.commit(OPEN), Some(Action::NextLayout));
    assert_eq!(
        keys.press(8, 30, OPEN, Default::default(), None, now),
        Route::Forward
    );
    keys.revoke(8, 30);
    keys.install(profile(vec![release]).prepare().unwrap());
    keys.apply(true, Masks::default());
    assert_eq!(keys.release(8, 30, true, Gate::Block, now), Route::Forward);
    for cancelled in [true, false] {
        assert_eq!(
            keys.press(8, 30, OPEN, Default::default(), None, now),
            Route::Consume
        );
        if !cancelled {
            keys.revoke(8, 30);
        }
        assert_eq!(keys.release(8, 30, cancelled, OPEN, now), Route::Consume);
    }
}

#[test]
fn multiple_release_intents_keep_origin_and_order_across_binding_replacement() {
    let mut overview = shortcut(Key::Code(32), Trigger::Release);
    overview.action = Action::Overview;
    let layout = shortcut(Key::Code(33), Trigger::Release);
    let mut keys = keys(profile(vec![overview, layout]));
    let now = Instant::now();
    for code in [32, 33] {
        keys.press(5, code, OPEN, Default::default(), None, now);
    }
    let intents = [33, 32].map(|code| {
        let Route::Release(intent) = keys.release(5, code, false, OPEN, now) else {
            panic!("expected a deferred release");
        };
        assert!(intent.matches(5, code));
        assert!(!intent.matches(6, code));
        assert!(!intent.matches(5, code ^ 1));
        intent
    });
    assert_eq!(keys.first_held(), None);
    assert_eq!(keys.release(5, 32, false, OPEN, now), Route::Consume);
    keys.install(profile(Vec::new()).prepare().unwrap());
    keys.apply(true, Masks::default());
    assert_eq!(
        intents.map(|intent| intent.commit(OPEN)),
        [Some(Action::NextLayout), Some(Action::Overview)]
    );
}

#[test]
fn only_live_release_intents_spend_cooldown_at_the_original_edge() {
    let mut binding = shortcut(Key::Symbol("z".into()), Trigger::Release);
    binding.cooldown_ms = 100;
    let mut keys = keys(Profile {
        repeat_rate_hz: 0,
        ..profile(vec![binding])
    });
    let start = Instant::now();
    let mut release = |device, code, group, ms| {
        let now = start + Duration::from_millis(ms);
        let mut mods = ModifiersState::default();
        mods.serialized.layout_effective = group;
        keys.press(device, code, OPEN, mods, None, now);
        let Route::Release(intent) = keys.release(device, code, false, OPEN, now) else {
            panic!("a release must not depend on repeat timing");
        };
        intent
    };
    // Same symbol in two layouts. Losing the original device or a newly
    // inhibited route must not delay another keyboard's valid release.
    drop(release(1, 44, 0, 0));
    assert_eq!(release(2, 21, 1, 1).commit(Gate::Inhibited), None);
    let first = release(1, 44, 0, 2);
    let early = release(2, 21, 1, 101);
    let due = release(2, 21, 1, 102);
    assert_eq!(first.commit(OPEN), Some(Action::NextLayout));
    assert_eq!(early.commit(OPEN), None);
    assert_eq!(due.commit(OPEN), Some(Action::NextLayout));
    assert_eq!(keys.deadline(), None);
}

#[test]
fn latest_prepared_map_waits_for_neutral_and_real_admission() {
    let now = Instant::now();
    let mut keys = keys(profile(Vec::new()));
    keys.press(3, 30, OPEN, Default::default(), None, now);
    for layout in ["fr", "de", "not-a-layout"] {
        if let Ok(next) = (Profile {
            layouts: vec![layout.into()],
            ..Profile::default()
        })
        .prepare()
        {
            keys.install(next);
        }
        assert!(keys.apply(true, Masks::default()).is_none());
        assert_eq!(keys.status().name, "English (US)");
    }
    assert_eq!(keys.release(3, 30, false, OPEN, now), Route::Forward);
    assert!(keys.apply(false, Masks::default()).is_none());
    assert!(keys.pending());
    keys.apply(true, Masks::default()).unwrap();
    assert_eq!(keys.status().name, "German");
}

#[test]
fn delayed_repeat_skips_backlog_obeys_shared_cooldown_and_never_rearms() {
    let mut repeat = shortcut(Key::Symbol("z".into()), Trigger::Repeat);
    repeat.cooldown_ms = 250;
    let config = Profile {
        repeat_delay_ms: 100,
        repeat_rate_hz: 5,
        ..profile(vec![repeat])
    };
    let mut keys = keys(config.clone());
    let start = Instant::now();
    let time = |ms| start + Duration::from_millis(ms);
    assert_eq!(
        keys.press(2, 44, OPEN, Default::default(), None, start),
        Route::Fire(Action::NextLayout)
    );
    assert_eq!(keys.deadline(), Some(time(250)));
    assert_eq!(keys.tick(OPEN, time(249)), None);
    assert_eq!(keys.tick(OPEN, time(5000)), Some(Action::NextLayout));
    assert_eq!(keys.tick(OPEN, time(5000)), None);
    assert_eq!(keys.deadline(), Some(time(5250)));
    keys.revoke(2, 44);
    assert_eq!(keys.deadline(), None);
    keys.release(2, 44, true, OPEN, time(5001));
    let mut de = ModifiersState::default();
    de.serialized.layout_effective = 1;
    assert_eq!(
        keys.press(7, 21, OPEN, de, None, time(5020)),
        Route::Consume
    );
    assert_eq!(keys.deadline(), Some(time(5250)));
    assert_eq!(keys.tick(Gate::Inhibited, time(5250)), None);
    assert_eq!(keys.tick(OPEN, time(6000)), None);
    assert_eq!(keys.deadline(), None);
    keys.release(7, 21, false, OPEN, time(6000));
    keys.install(
        Profile {
            repeat_rate_hz: 0,
            ..config
        }
        .prepare()
        .unwrap(),
    );
    keys.apply(true, Masks::default()).unwrap();
    assert_eq!(
        keys.press(7, 21, OPEN, de, None, time(6001)),
        Route::Fire(Action::NextLayout)
    );
    assert_eq!(keys.deadline(), None);
}

#[test]
fn inhibition_and_safety_take_precedence_over_shortcuts() {
    let mut keys = keys(Profile::default());
    let now = Instant::now();
    let logo = ModifiersState {
        logo: true,
        ..Default::default()
    };
    for (gate, code, route) in [
        (OPEN, 88, Route::Callback),
        (Gate::Inhibited, 88, Route::Forward),
        (Gate::Inhibited, 1, Route::Escape),
        (Gate::Block, 1, Route::Consume),
        (Gate::Open(Scope::Plain), 24, Route::Forward),
        (Gate::Guarded(Scope::Workspace), 24, Route::Consume),
        (Gate::Inhibited, 24, Route::Forward),
        (OPEN, 24, Route::Fire(Action::Overview)),
    ] {
        assert_eq!(keys.press(1, code, gate, logo, None, now), route);
        let paired = if route == Route::Forward {
            Route::Forward
        } else {
            Route::Consume
        };
        assert_eq!(keys.release(1, code, false, OPEN, now), paired);
    }
}

#[test]
fn desktop_chords_own_one_pair_but_not_f12_or_inhibited_input() {
    let mut keys = keys(Profile::desktop());
    let now = Instant::now();
    let logo = ModifiersState {
        logo: true,
        ..Default::default()
    };
    let guarded = Gate::Guarded(Scope::Desktop);
    let plain = Gate::Open(Scope::Plain);
    let mut check = |gate, code, mods, expected| {
        assert_eq!(keys.press(1, code, gate, mods, None, now), expected);
        assert!(!keys.accepts(1, code, true));
        assert_eq!(keys.tick(DESKTOP, now + Duration::from_secs(5)), None);
        let up = if expected == Route::Forward {
            Route::Forward
        } else {
            Route::Consume
        };
        assert_eq!(keys.release(1, code, false, Gate::Block, now), up);
    };
    for (gate, code, shift, expected) in [
        (DESKTOP, 16, false, Route::Fire(Action::Close)),
        (DESKTOP, 16, true, Route::Fire(Action::Quit)),
        (DESKTOP, 31, true, Route::Fire(Action::StopSharing)),
        (DESKTOP, 25, false, Route::Fire(Action::Screenshot)),
        (OPEN, 25, false, Route::Forward),
        (guarded, 25, false, Route::Consume),
        (Gate::InhibitedDesktop, 25, false, Route::Forward),
        (Gate::BlockedDesktop, 25, false, Route::Consume),
        (Gate::Locker, 25, false, Route::Forward),
        (DESKTOP, 25, true, Route::Fire(Action::ScreenshotOutput)),
        (OPEN, 25, true, Route::Forward),
        (guarded, 25, true, Route::Consume),
        (Gate::InhibitedDesktop, 25, true, Route::Forward),
        (Gate::BlockedDesktop, 25, true, Route::Consume),
        (Gate::Locker, 25, true, Route::Forward),
        (DESKTOP, 31, false, Route::Forward),
        (
            DESKTOP,
            104,
            true,
            Route::Fire(Action::MoveToPreviousWorkspace),
        ),
        (DESKTOP, 109, true, Route::Fire(Action::MoveToNextWorkspace)),
        (DESKTOP, 57, false, Route::Fire(Action::ToggleLayout)),
        (DESKTOP, 34, false, Route::Fire(Action::ToggleGrid)),
        (OPEN, 34, false, Route::Forward),
        (plain, 34, false, Route::Forward),
        (guarded, 34, false, Route::Consume),
        (Gate::InhibitedDesktop, 34, false, Route::Forward),
        (Gate::BlockedDesktop, 34, false, Route::Consume),
        (Gate::Locker, 34, false, Route::Forward),
        (DESKTOP, 57, true, Route::Fire(Action::ToggleFloating)),
        (OPEN, 57, true, Route::Forward),
        (guarded, 57, true, Route::Consume),
        (Gate::InhibitedDesktop, 57, true, Route::Forward),
        (Gate::BlockedDesktop, 57, true, Route::Consume),
        (DESKTOP, 20, false, Route::Fire(Action::ToggleAlwaysOnTop)),
        (OPEN, 20, false, Route::Forward),
        (plain, 20, false, Route::Forward),
        (guarded, 20, false, Route::Consume),
        (Gate::InhibitedDesktop, 20, false, Route::Forward),
        (Gate::BlockedDesktop, 20, false, Route::Consume),
        (Gate::Locker, 20, false, Route::Forward),
        (Gate::Block, 20, false, Route::Consume),
        (DESKTOP, 20, true, Route::Fire(Action::ToggleSticky)),
        (OPEN, 20, true, Route::Forward),
        (plain, 20, true, Route::Forward),
        (guarded, 20, true, Route::Consume),
        (Gate::InhibitedDesktop, 20, true, Route::Forward),
        (Gate::BlockedDesktop, 20, true, Route::Consume),
        (Gate::Locker, 20, true, Route::Forward),
        (Gate::Block, 20, true, Route::Consume),
        (DESKTOP, 50, false, Route::Fire(Action::ToggleMaximized)),
        (DESKTOP, 50, true, Route::Fire(Action::ToggleMonocle)),
        (OPEN, 50, true, Route::Forward),
        (plain, 50, true, Route::Forward),
        (guarded, 50, true, Route::Consume),
        (Gate::InhibitedDesktop, 50, true, Route::Forward),
        (Gate::BlockedDesktop, 50, true, Route::Consume),
        (Gate::Locker, 50, true, Route::Forward),
        (Gate::Block, 50, true, Route::Consume),
        (DESKTOP, 33, false, Route::Fire(Action::ToggleFullscreen)),
        (
            DESKTOP,
            33,
            true,
            Route::Fire(Action::ToggleSimulatedFullscreen),
        ),
        (OPEN, 33, true, Route::Forward),
        (plain, 33, true, Route::Forward),
        (guarded, 33, true, Route::Consume),
        (Gate::InhibitedDesktop, 33, true, Route::Forward),
        (Gate::BlockedDesktop, 33, true, Route::Consume),
        (Gate::Locker, 33, true, Route::Forward),
        (Gate::Block, 33, true, Route::Consume),
        (DESKTOP, 35, false, Route::Fire(Action::Minimize)),
        (DESKTOP, 35, true, Route::Fire(Action::RestoreMinimized)),
        (OPEN, 35, false, Route::Forward),
        (OPEN, 35, true, Route::Forward),
        (guarded, 35, false, Route::Consume),
        (guarded, 35, true, Route::Consume),
        (Gate::InhibitedDesktop, 35, false, Route::Forward),
        (Gate::InhibitedDesktop, 35, true, Route::Forward),
        (Gate::BlockedDesktop, 35, false, Route::Consume),
        (Gate::BlockedDesktop, 35, true, Route::Consume),
        (OPEN, 50, false, Route::Forward),
        (guarded, 33, false, Route::Consume),
        (Gate::InhibitedDesktop, 33, false, Route::Forward),
        (Gate::BlockedDesktop, 50, false, Route::Consume),
        (DESKTOP, 104, false, Route::Fire(Action::PreviousWorkspace)),
        (DESKTOP, 109, false, Route::Fire(Action::NextWorkspace)),
        (OPEN, 104, true, Route::Forward),
        (guarded, 109, true, Route::Consume),
        (Gate::InhibitedDesktop, 104, true, Route::Forward),
        (Gate::BlockedDesktop, 109, true, Route::Consume),
        (OPEN, 31, true, Route::Forward),
        (guarded, 16, true, Route::Consume),
        (Gate::Inhibited, 16, true, Route::Forward),
        (plain, 28, false, Route::Forward),
        (DESKTOP, 88, false, Route::Forward),
        (guarded, 88, false, Route::Forward),
        (OPEN, 88, false, Route::Callback),
        (plain, 88, false, Route::Callback),
    ] {
        check(gate, code, ModifiersState { shift, ..logo }, expected);
    }
    for (code, shift, ctrl, action) in [
        (59, false, false, Action::ShortcutHelp),
        (47, false, false, Action::ToggleVertical),
        (48, false, false, Action::ToggleSplit),
        (48, true, false, Action::RotateSplit),
        (48, false, true, Action::CycleSplit),
        (26, false, false, Action::StackLeft),
        (27, false, false, Action::Unstack),
        (15, false, false, Action::ToggleTabs),
        (19, false, false, Action::CycleWidth),
        (17, false, false, Action::ToggleFit),
        (19, true, false, Action::CycleHeight),
        (19, false, true, Action::ResetHeight),
        (12, true, false, Action::Stash),
        (12, false, false, Action::ToggleScratchpad),
        (12, false, true, Action::CycleScratchpad),
    ] {
        let mods = ModifiersState {
            shift,
            ctrl,
            ..logo
        };
        for (gate, expected) in [
            (DESKTOP, Route::Fire(action)),
            (OPEN, Route::Forward),
            (plain, Route::Forward),
            (guarded, Route::Consume),
            (Gate::InhibitedDesktop, Route::Forward),
            (Gate::BlockedDesktop, Route::Consume),
            (Gate::Locker, Route::Forward),
            (Gate::Block, Route::Consume),
        ] {
            check(gate, code, mods, expected);
        }
    }
}

#[test]
fn window_switches_use_physical_keys_in_both_directions_only_on_an_open_desktop() {
    let mut keys = keys(Profile {
        layouts: vec!["us".into(), "ru".into()],
        ..Profile::desktop()
    });
    let now = Instant::now();
    for (code, ctrl, logo, scope) in [
        (15, false, false, WindowScope::Global),
        (15, true, false, WindowScope::Workspace),
        (15, false, true, WindowScope::Output),
        (41, false, false, WindowScope::App),
    ] {
        for shift in [false, true] {
            let mut mods = ModifiersState {
                alt: true,
                shift,
                ctrl,
                logo,
                ..Default::default()
            };
            mods.serialized.layout_effective = 1;
            for (gate, down) in [
                (DESKTOP, Route::Fire(Action::SwitchWindow(scope))),
                (OPEN, Route::Forward),
                (Gate::InhibitedDesktop, Route::Forward),
                (Gate::Locker, Route::Forward),
                (Gate::Guarded(Scope::Desktop), Route::Consume),
                (Gate::BlockedDesktop, Route::Consume),
            ] {
                let up = if down == Route::Forward {
                    Route::Forward
                } else {
                    Route::Consume
                };
                assert_eq!(keys.press(1, code, gate, mods, None, now), down);
                assert_eq!(keys.release(1, code, false, DESKTOP, now), up);
            }
        }
    }
}

#[test]
fn window_switches_require_reachable_non_modifier_keys_where_mapped() {
    let switch = |key| Binding {
        action: Action::SwitchWindow(WindowScope::Global),
        modifiers: Modifiers {
            alt: true,
            ..Default::default()
        },
        ..shortcut(key, Trigger::Press)
    };
    for code in [1, 42, 56, 125] {
        assert!(profile(vec![switch(Key::Code(code))]).prepare().is_err());
    }
    assert!(
        profile(vec![switch(Key::Symbol("Escape".into()))])
            .prepare()
            .is_err()
    );
    let no_alt = || vec!["lv3:alt_switch".into()];
    let explicit = Profile {
        options: no_alt(),
        ..profile(vec![switch(Key::Code(15))])
    };
    assert!(explicit.prepare().is_err());
    let mut implicit = keys(Profile {
        layouts: vec!["us".into()],
        options: no_alt(),
        ..Profile::desktop()
    });
    let mods = ModifiersState {
        logo: true,
        ..Default::default()
    };
    assert_eq!(
        implicit.press(1, 15, DESKTOP, mods, None, Instant::now()),
        Route::Fire(Action::ToggleTabs)
    );
    let missing_super = Profile {
        options: vec!["altwin:alt_win".into()],
        ..profile(vec![Binding {
            modifiers: Modifiers { alt: true, ..SUPER },
            ..switch(Key::Code(15))
        }])
    };
    assert!(missing_super.prepare().is_err());

    let mut keys = keys(profile(vec![switch(Key::Symbol("udiaeresis".into()))]));
    let now = Instant::now();
    let mut mods = ModifiersState {
        alt: true,
        ..Default::default()
    };
    assert_eq!(keys.press(1, 26, DESKTOP, mods, None, now), Route::Forward);
    assert_eq!(keys.release(1, 26, false, DESKTOP, now), Route::Forward);
    mods.serialized.layout_effective = 1;
    assert_eq!(
        keys.press(1, 26, DESKTOP, mods, None, now),
        Route::Fire(Action::SwitchWindow(WindowScope::Global))
    );
}

#[test]
fn column_keys_are_physical_but_symbolic_aliases_follow_the_active_group() {
    let mut bindings = Profile::desktop().bindings.unwrap();
    let chords = [
        (47, "v", false, false, Action::ToggleVertical),
        (48, "b", false, false, Action::ToggleSplit),
        (48, "b", true, false, Action::RotateSplit),
        (48, "b", false, true, Action::CycleSplit),
        (26, "bracketleft", false, false, Action::StackLeft),
        (27, "bracketright", false, false, Action::Unstack),
        (15, "Tab", false, false, Action::ToggleTabs),
        (19, "r", false, false, Action::CycleWidth),
        (17, "w", false, false, Action::ToggleFit),
        (19, "r", true, false, Action::CycleHeight),
        (19, "r", false, true, Action::ResetHeight),
    ];
    for &(_, symbol, shift, ctrl, ref action) in &chords {
        bindings.push(Binding {
            action: action.clone(),
            modifiers: Modifiers {
                shift,
                ctrl,
                ..Default::default()
            },
            ..shortcut(Key::Symbol(symbol.into()), Trigger::Press)
        });
    }
    let mut keys = keys(Profile {
        layouts: vec!["us".into(), "ru".into()],
        bindings: Some(bindings),
        ..Profile::default()
    });
    let now = Instant::now();
    for (code, symbol, shift, ctrl, action) in chords {
        for (group, logo, fire) in [
            (0, true, true),
            (1, true, true),
            (0, false, true),
            (1, false, symbol == "Tab"),
        ] {
            let mut mods = ModifiersState {
                logo,
                shift,
                ctrl,
                ..Default::default()
            };
            mods.serialized.layout_effective = group;
            let (down, up) = if fire {
                (Route::Fire(action.clone()), Route::Consume)
            } else {
                (Route::Forward, Route::Forward)
            };
            assert_eq!(keys.press(1, code, DESKTOP, mods, None, now), down);
            assert_eq!(keys.release(1, code, false, DESKTOP, now), up);
        }
    }
}

#[test]
fn tag_shortcuts_keep_names_private_and_respect_desktop_grabs() {
    let now = Instant::now();
    for (action, title) in [
        (
            Action::ToggleWindowTag("private".into()),
            "Toggle window tag",
        ),
        (
            Action::ToggleWorkspaceSubscription("private".into()),
            "Toggle workspace subscription",
        ),
    ] {
        let config = profile(vec![super::shortcut(49, action.clone())]);
        assert!(!format!("{config:?}").contains("private"));
        assert_eq!(format!("{action:?}"), title);
        let mut keys = keys(config);
        let guide = keys.guide(0);
        let row = (0..guide.len())
            .map(|i| guide.row(i).unwrap())
            .find(|row| row.keys == "Super+N")
            .unwrap();
        assert_eq!(row.title, title);
        let mods = ModifiersState {
            logo: true,
            ..Default::default()
        };
        for (gate, down, up) in [
            (Gate::Open(Scope::Plain), Route::Forward, Route::Forward),
            (OPEN, Route::Forward, Route::Forward),
            (Gate::InhibitedDesktop, Route::Forward, Route::Forward),
            (Gate::BlockedDesktop, Route::Consume, Route::Consume),
            (
                Gate::Guarded(Scope::Desktop),
                Route::Consume,
                Route::Consume,
            ),
            (DESKTOP, Route::Fire(action), Route::Consume),
        ] {
            assert_eq!(keys.press(1, 49, gate, mods, None, now), down);
            assert!(!keys.accepts(1, 49, true));
            assert_eq!(keys.tick(DESKTOP, now + Duration::from_secs(1)), None);
            assert_eq!(keys.release(1, 49, false, DESKTOP, now), up);
        }
    }
}

#[test]
fn desktop_actions_only_fire_on_a_fresh_press_after_cooldown() {
    for action in [
        Action::ShortcutHelp,
        Action::ToggleVertical,
        Action::ToggleGrid,
        Action::ToggleMonocle,
        Action::ToggleDeck,
        Action::ToggleSplit,
        Action::RotateSplit,
        Action::CycleSplit,
        Action::IncreaseMasterCount,
        Action::DecreaseMasterCount,
        Action::CycleMasterWidth,
        Action::SwitchSharing,
        Action::TogglePresentation,
        Action::ZoomIn,
        Action::ZoomOut,
        Action::ResetZoom,
        Action::Screenshot,
        Action::ScreenshotOutput,
        Action::ScreenshotWindow,
        Action::ToggleScratchWorkspace,
        Action::MoveToPreviousWorkspace,
        Action::MoveToNextWorkspace,
        Action::StackLeft,
        Action::Unstack,
        Action::ToggleTabs,
        Action::CycleWidth,
        Action::ToggleFit,
        Action::CycleHeight,
        Action::ResetHeight,
        Action::ToggleFloating,
        Action::ToggleAlwaysOnTop,
        Action::ToggleSticky,
        Action::ToggleWindowTag("studio".into()),
        Action::ToggleWorkspaceSubscription("studio".into()),
        Action::ToggleMaximized,
        Action::ToggleFullscreen,
        Action::ToggleSimulatedFullscreen,
        Action::Minimize,
        Action::RestoreMinimized,
        Action::Stash,
        Action::ToggleScratchpad,
        Action::CycleScratchpad,
        scratchpad("notes", &["foot"]),
    ] {
        let config = |trigger| {
            let mut bindings = vec![Binding {
                action: action.clone(),
                cooldown_ms: 100,
                ..shortcut(Key::Code(30), trigger)
            }];
            if action == Action::ZoomIn {
                bindings.push(super::shifted(35, Action::ResetZoom));
            }
            if action == Action::Minimize {
                bindings.push(super::shifted(35, Action::RestoreMinimized));
            }
            if matches!(
                action,
                Action::Stash
                    | Action::ToggleScratchpad
                    | Action::CycleScratchpad
                    | Action::Scratchpad { .. }
            ) {
                bindings.push(super::shifted(12, Action::Stash));
                bindings.push(super::shortcut(12, Action::ToggleScratchpad));
            }
            profile(bindings)
        };
        assert!(config(Trigger::Repeat).prepare().is_err());
        assert!(config(Trigger::Release).prepare().is_err());
        let mut keys = keys(config(Trigger::Press));
        let start = Instant::now();
        for (ms, fire) in [(0, true), (99, false), (100, true)] {
            let now = start + Duration::from_millis(ms);
            let expected = if fire {
                Route::Fire(action.clone())
            } else {
                Route::Consume
            };
            assert_eq!(
                keys.press(1, 30, DESKTOP, ModifiersState::default(), None, now),
                expected
            );
            assert_eq!(keys.release(1, 30, false, DESKTOP, now), Route::Consume);
        }
    }
}

#[test]
fn switching_sharing_requires_a_fresh_uninhibited_desktop_press() {
    let mut keys = keys(profile(vec![Binding {
        action: Action::SwitchSharing,
        ..shortcut(Key::Code(30), Trigger::Press)
    }]));
    let now = Instant::now();
    for (gate, down, up) in [
        (Gate::InhibitedDesktop, Route::Forward, Route::Forward),
        (Gate::Locker, Route::Forward, Route::Forward),
        (Gate::BlockedDesktop, Route::Consume, Route::Consume),
        (OPEN, Route::Forward, Route::Forward),
        (DESKTOP, Route::Fire(Action::SwitchSharing), Route::Consume),
    ] {
        assert_eq!(
            keys.press(1, 30, gate, ModifiersState::default(), None, now),
            down
        );
        assert!(!keys.accepts(1, 30, true));
        assert_eq!(keys.tick(DESKTOP, now + Duration::from_secs(1)), None);
        assert_eq!(keys.release(1, 30, false, DESKTOP, now), up);
    }
}

#[test]
fn only_protective_keys_cross_desktop_grabs_and_inhibition() {
    let mut keys = keys(Profile::desktop());
    let now = Instant::now();
    let logo = ModifiersState {
        logo: true,
        ..Default::default()
    };
    let guarded = Gate::Guarded(Scope::Desktop);
    for (gate, expected_lock, expected_spawn) in [
        (guarded, Route::Fire(Action::Lock), Route::Consume),
        (
            Gate::BlockedDesktop,
            Route::Fire(Action::Lock),
            Route::Consume,
        ),
        (
            Gate::InhibitedDesktop,
            Route::Fire(Action::Lock),
            Route::Forward,
        ),
        (Gate::Locker, Route::Forward, Route::Forward),
        (Gate::Block, Route::Consume, Route::Consume),
        (Gate::Open(Scope::Plain), Route::Forward, Route::Forward),
    ] {
        let expected_stop = match expected_lock {
            Route::Fire(Action::Lock) => Route::Fire(Action::StopSharing),
            Route::Forward => Route::Forward,
            Route::Consume => Route::Consume,
            _ => unreachable!(),
        };
        for (code, expected) in [
            (38, expected_lock),
            (31, expected_stop),
            (28, expected_spawn),
        ] {
            let mods = ModifiersState {
                shift: code == 31,
                ..logo
            };
            assert_eq!(keys.press(1, code, gate, mods, None, now), expected);
            assert!(!keys.accepts(1, code, true));
            assert_eq!(keys.tick(DESKTOP, now + Duration::from_secs(1)), None);
            let up = if expected == Route::Forward {
                Route::Forward
            } else {
                Route::Consume
            };
            assert_eq!(keys.release(1, code, true, gate, now), up);
        }
    }
    assert_eq!(keys.press(1, 38, OPEN, logo, None, now), Route::Forward);
    assert_eq!(keys.release(1, 38, false, OPEN, now), Route::Forward);
    keys.install(
        Profile {
            bindings: Some(vec![]),
            ..Profile::default()
        }
        .prepare()
        .unwrap(),
    );
    keys.apply(true, Masks::default());
    assert_eq!(keys.press(1, 38, DESKTOP, logo, None, now), Route::Forward);
    assert_eq!(keys.release(1, 38, false, DESKTOP, now), Route::Forward);
}

#[test]
fn protective_chord_is_immediate_and_uses_the_configured_modifiers() {
    let lock = Binding {
        modifiers: Modifiers {
            ctrl: true,
            ..Default::default()
        },
        action: Action::Lock,
        ..shortcut(Key::Symbol("x".into()), Trigger::Press)
    };
    for (trigger, cooldown_ms) in [
        (Trigger::Release, 0),
        (Trigger::Repeat, 0),
        (Trigger::Press, 1),
    ] {
        assert!(
            profile(vec![Binding {
                trigger,
                cooldown_ms,
                ..lock.clone()
            }])
            .prepare()
            .is_err()
        );
    }
    let mut keys = keys(Profile {
        options: vec!["ctrl:swapcaps".into()],
        ..profile(vec![lock])
    });
    let now = Instant::now();
    let gate = Gate::BlockedDesktop;
    let plain = ModifiersState::default();
    // Even an overview that swallows the entire pair must honor a remapped
    // Control key. Cancelling that key must not leave a synthetic modifier.
    for (modifier, expected) in [(29, Route::Consume), (58, Route::Fire(Action::Lock))] {
        assert_eq!(
            keys.press(7, modifier, gate, plain, None, now),
            Route::Consume
        );
        assert_eq!(keys.press(7, 45, gate, plain, None, now), expected);
        assert_eq!(keys.release(7, 45, false, gate, now), Route::Consume);
        assert_eq!(keys.release(7, modifier, true, gate, now), Route::Consume);
        assert_eq!(keys.press(7, 45, DESKTOP, plain, None, now), Route::Forward);
        assert_eq!(keys.release(7, 45, false, DESKTOP, now), Route::Forward);
    }
}

#[test]
fn zoom_must_have_a_way_back_in_every_layout() {
    let mut bindings = vec![super::shortcut(35, Action::ZoomIn)];
    assert!(profile(bindings.clone()).prepare().is_err());
    for (symbol, action, valid) in [
        ("udiaeresis", Action::ZoomOut, false),
        ("semicolon", Action::ResetZoom, true),
    ] {
        bindings.push(Binding {
            action,
            modifiers: SUPER,
            ..shortcut(Key::Symbol(symbol.into()), Trigger::Press)
        });
        assert_eq!(profile(bindings.clone()).prepare().is_ok(), valid);
    }
}

#[test]
fn minimize_requires_reachable_restore_in_every_layout_without_protective_bindings() {
    let minimize = super::shortcut(35, Action::Minimize);
    let restore = |name: &str| Binding {
        action: Action::RestoreMinimized,
        modifiers: SUPER,
        ..shortcut(Key::Symbol(name.into()), Trigger::Press)
    };
    let mut bindings = vec![minimize];
    assert!(profile(bindings.clone()).prepare().is_err());
    bindings.push(restore("udiaeresis"));
    assert!(profile(bindings.clone()).prepare().is_err());
    bindings.push(restore("semicolon"));
    assert!(profile(bindings).prepare().unwrap().can_restore_minimized());

    let missing_super = Profile {
        options: vec!["altwin:alt_win".into()],
        ..profile(vec![
            Binding {
                action: Action::Minimize,
                ..shortcut(Key::Code(35), Trigger::Press)
            },
            super::shifted(35, Action::RestoreMinimized),
        ])
    };
    assert!(missing_super.prepare().is_err());
}

#[test]
fn restore_must_survive_a_deferred_keymap_replacement() {
    let restore = || {
        profile(vec![super::shifted(35, Action::RestoreMinimized)])
            .prepare()
            .unwrap()
    };
    let mut keys = keys(Profile {
        layouts: vec!["us".into()],
        ..Profile::desktop()
    });
    assert!(keys.can_restore_minimized());
    let now = Instant::now();
    keys.press(1, 30, DESKTOP, Default::default(), None, now);
    keys.install(profile(Vec::new()).prepare().unwrap());
    assert!(keys.apply(true, Masks::default()).is_none());
    assert!(keys.pending());
    assert!(!keys.can_restore_minimized());
    keys.install(restore());
    assert!(keys.can_restore_minimized());
    keys.release(1, 30, false, DESKTOP, now);
    keys.apply(true, Masks::default()).unwrap();

    keys.install(profile(Vec::new()).prepare().unwrap());
    keys.apply(true, Masks::default());
    keys.install(restore());
    assert!(!keys.can_restore_minimized());
    keys.apply(true, Masks::default());
    assert!(keys.can_restore_minimized());
}

#[test]
fn scratchpads_require_both_recovery_chords_in_every_layout_but_not_cycle() {
    assert!(
        profile(vec![super::shortcut(49, scratchpad("notes", &["foot"]))])
            .prepare()
            .is_err()
    );
    assert!(
        profile(vec![super::with_ctrl(12, Action::CycleScratchpad)])
            .prepare()
            .is_err()
    );
    for (required, other) in [
        (Action::Stash, Action::ToggleScratchpad),
        (Action::ToggleScratchpad, Action::Stash),
    ] {
        let recovery = |name: &str| Binding {
            action: required.clone(),
            modifiers: SUPER,
            ..shortcut(Key::Symbol(name.into()), Trigger::Press)
        };
        let mut bindings = vec![Binding {
            action: other,
            ..shortcut(Key::Code(30), Trigger::Press)
        }];
        assert!(profile(bindings.clone()).prepare().is_err());
        bindings.push(recovery("udiaeresis"));
        assert!(profile(bindings.clone()).prepare().is_err());
        bindings.push(recovery("semicolon"));
        let mut config = profile(bindings);
        assert!(config.clone().prepare().unwrap().can_recover_scratchpad());
        config.options.push("altwin:alt_win".into());
        assert!(config.prepare().is_err());
    }
}

#[test]
fn named_scratchpads_require_valid_names_and_one_literal_command_per_name() {
    let config = |action| {
        profile(vec![
            super::shifted(12, Action::Stash),
            super::shortcut(12, Action::ToggleScratchpad),
            super::shortcut(49, scratchpad("notes", &["foot", "a b"])),
            super::shortcut(50, action),
        ])
    };
    for name in ["", "a b", "a/b", "ä", &"a".repeat(65)] {
        assert!(config(scratchpad(name, &["foot"])).prepare().is_err());
    }
    for command in [&[][..], &["  "], &["foot", "a\0b"]] {
        assert!(config(scratchpad("other", command)).prepare().is_err());
    }
    assert!(
        config(scratchpad("notes", &["foot", "a", "b"]))
            .prepare()
            .is_err()
    );
    for action in [
        scratchpad("notes", &["foot", "a b"]),
        scratchpad("Notes", &["editor"]),
        scratchpad(&"a0_-".repeat(16), &["foot"]),
        scratchpad(".", &["foot"]),
    ] {
        config(action).prepare().unwrap();
    }
}

#[test]
fn held_scratchpad_key_requires_a_new_desktop_press_after_rebinding() {
    let config = |action| {
        profile(vec![
            super::shifted(12, Action::Stash),
            super::shortcut(12, Action::ToggleScratchpad),
            Binding {
                action,
                ..shortcut(Key::Code(49), Trigger::Press)
            },
        ])
    };
    let old = scratchpad("notes", &["foot"]);
    let new = scratchpad("notes", &["editor"]);
    let mut keys = keys(config(old.clone()));
    let now = Instant::now();
    let mods = ModifiersState::default();
    assert_eq!(keys.press(1, 49, OPEN, mods, None, now), Route::Forward);
    assert_eq!(keys.release(1, 49, false, OPEN, now), Route::Forward);
    assert_eq!(
        keys.press(1, 49, DESKTOP, mods, None, now),
        Route::Fire(old)
    );
    keys.install(config(new.clone()).prepare().unwrap());
    keys.apply(true, Masks::default());
    assert!(!keys.accepts(1, 49, true));
    let now = now + Duration::from_secs(5);
    assert_eq!(keys.tick(DESKTOP, now), None);
    assert_eq!(keys.release(1, 49, false, DESKTOP, now), Route::Consume);
    assert_eq!(
        keys.press(1, 49, DESKTOP, mods, None, now),
        Route::Fire(new)
    );
}

#[test]
fn scratchpad_recovery_requires_both_live_and_deferred_maps() {
    let recovery = || {
        profile(vec![
            super::shifted(12, Action::Stash),
            super::shortcut(12, Action::ToggleScratchpad),
        ])
        .prepare()
        .unwrap()
    };
    let mut keys = keys(Profile {
        layouts: vec!["us".into()],
        ..Profile::desktop()
    });
    assert!(keys.can_recover_scratchpad());
    let now = Instant::now();
    keys.press(1, 30, DESKTOP, Default::default(), None, now);
    keys.install(recovery());
    assert!(keys.can_recover_scratchpad());
    keys.install(
        profile(vec![super::shifted(35, Action::RestoreMinimized)])
            .prepare()
            .unwrap(),
    );
    assert!(keys.apply(true, Masks::default()).is_none());
    assert!(keys.pending());
    assert!(keys.can_restore_minimized());
    assert!(!keys.can_recover_scratchpad());
    keys.release(1, 30, false, DESKTOP, now);
    keys.apply(true, Masks::default()).unwrap();

    keys.install(recovery());
    assert!(!keys.can_recover_scratchpad());
    keys.apply(true, Masks::default());
    assert!(keys.can_recover_scratchpad());
    assert!(!keys.can_restore_minimized());
}

#[test]
fn stop_sharing_requires_reachable_keys_in_each_layout() {
    let stop = |name: &str| Binding {
        action: Action::StopSharing,
        ..shortcut(Key::Symbol(name.into()), Trigger::Press)
    };
    let german = stop("udiaeresis");
    assert!(
        !profile(vec![german.clone()])
            .prepare()
            .unwrap()
            .can_stop_sharing()
    );
    let both = profile(vec![german, stop("semicolon")]).prepare().unwrap();
    assert!(both.can_stop_sharing());
    let missing_super = Profile {
        layouts: vec!["us".into()],
        options: vec!["altwin:alt_win".into()],
        bindings: Some(vec![super::shifted(31, Action::StopSharing)]),
        ..Profile::default()
    };
    assert!(!missing_super.prepare().unwrap().can_stop_sharing());
    assert!(profile(vec![stop("Shift_L")]).prepare().is_err());
}

#[test]
fn vt_reservation_rejects_bindings_with_only_a_remapped_console_chord() {
    // Physical Alt is the only Super on this keyboard.
    let map = xkb::Keymap::new_from_string(
        &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
        r#"xkb_keymap {
            xkb_keycodes {
                <LCTL> = 37; <LALT> = 64; <FK07> = 73; <AC01> = 38;
            };
            xkb_types { include "basic" };
            xkb_compatibility { include "complete" };
            xkb_symbols {
                key <LCTL> { [ Control_L ] }; key <LALT> { [ Super_L ] };
                key <FK07> { [ F7 ] }; key <AC01> { [ a ] };
                modifier_map Control { <LCTL> };
                modifier_map Mod4 { <LALT> };
            };
        };"#
        .into(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .unwrap();
    let plan = |code, action| {
        super::Plan::compile(
            &map,
            vec![Binding {
                action,
                modifiers: Modifiers {
                    ctrl: true,
                    ..SUPER
                },
                ..shortcut(Key::Code(code), Trigger::Press)
            }],
            false,
            Default::default(),
        )
    };
    assert!(plan(30, Action::StopSharing).unwrap().can_stop_sharing);
    assert!(plan(30, Action::Lock).is_ok());
    assert!(plan(65, Action::StopSharing).is_err());
    assert!(plan(65, Action::Lock).is_err());
}

#[test]
fn stop_sharing_accepts_mapped_extended_evdev_keys() {
    let now = Instant::now();
    // KEY_SELECT and KEY_ALS_TOGGLE live on opposite sides of BTN_DPAD.
    for (code, key) in [
        (353, Key::Code(353)),
        (353, Key::Symbol("XF86Select".into())),
        (560, Key::Code(560)),
    ] {
        let prepared = Profile {
            layouts: vec!["us".into()],
            bindings: Some(vec![Binding {
                action: Action::StopSharing,
                ..shortcut(key, Trigger::Press)
            }]),
            ..Profile::default()
        }
        .prepare()
        .unwrap();
        let reachable = prepared.can_stop_sharing();
        let mut keys = Keys::default();
        keys.install(prepared);
        keys.apply(true, Masks::default());
        for (gate, expected) in [
            (Gate::Block, Route::Consume),
            (DESKTOP, Route::Fire(Action::StopSharing)),
            (Gate::InhibitedDesktop, Route::Fire(Action::StopSharing)),
        ] {
            assert_eq!(
                keys.press(1, code, gate, ModifiersState::default(), None, now),
                expected
            );
            assert_eq!(keys.release(1, code, false, gate, now), Route::Consume);
        }
        assert!(reachable, "profile rejected working evdev key {code}");
    }
}

#[test]
fn stop_sharing_rejects_mapped_buttons_and_symbol_less_keys() {
    // A custom keymap may assign real symbols even to a mouse, gamepad
    // (D-pad and rear grip), or trigger-happy button. They are not keys.
    let map = xkb::Keymap::new_from_string(
        &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
        r#"xkb_keymap {
            xkb_keycodes {
                <MSE> = 280; <PAD> = 552; <GRIP> = 556; <TRIG> = 712;
                <KEY> = 38; <NONE> = 39;
            };
            xkb_types { include "basic" };
            xkb_compatibility {};
            xkb_symbols {
                key <MSE> { [ F13 ] }; key <PAD> { [ F14 ] };
                key <GRIP> { [ F15 ] }; key <TRIG> { [ F16 ] };
                key <KEY> { [ a ] }; key <NONE> { [ NoSymbol ] };
            };
        };"#
        .into(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .unwrap();
    let reachable = |code| {
        super::Plan::compile(
            &map,
            vec![Binding {
                action: Action::StopSharing,
                ..shortcut(Key::Code(code), Trigger::Press)
            }],
            false,
            Default::default(),
        )
        .unwrap()
        .can_stop_sharing
    };
    assert!(reachable(30));
    assert!(!reachable(31));
    for code in [0x110, 0x220, 0x224, 0x2c0] {
        assert!(
            !map.key_get_syms_by_level((code + 8).into(), 0, 0)
                .is_empty()
        );
        assert!(!reachable(code), "button {code:#x} cannot stop sharing");
    }
}

#[test]
fn stop_during_overview_owns_the_pair_even_across_rebinding() {
    let mut keys = keys(Profile::desktop());
    let now = Instant::now();
    let plain = ModifiersState::default();
    let gate = Gate::BlockedDesktop;
    for code in [125, 42] {
        assert_eq!(keys.press(1, code, gate, plain, None, now), Route::Consume);
    }
    assert_eq!(
        keys.press(1, 31, gate, plain, None, now),
        Route::Fire(Action::StopSharing)
    );
    let moved = Profile {
        bindings: Some(vec![super::shifted(30, Action::StopSharing)]),
        ..Profile::default()
    };
    keys.install(moved.prepare().unwrap());
    keys.apply(true, Masks::default());
    assert!(!keys.accepts(1, 31, true));
    assert_eq!(keys.release(1, 31, false, DESKTOP, now), Route::Consume);
    assert_eq!(keys.press(1, 31, gate, plain, None, now), Route::Consume);
    assert_eq!(keys.release(1, 31, false, gate, now), Route::Consume);
    assert_eq!(
        keys.press(1, 30, gate, plain, None, now),
        Route::Fire(Action::StopSharing)
    );
    assert_eq!(keys.release(1, 30, true, gate, now), Route::Consume);
    assert_eq!(keys.release(1, 42, true, gate, now), Route::Consume);
    assert_eq!(keys.press(1, 30, gate, plain, None, now), Route::Consume);
}

#[test]
fn overview_stop_and_lock_are_synchronous_and_orphan_input_cannot_run_commands() {
    let dir = tempfile::tempdir().unwrap();
    let socket = ListeningSocket::bind_absolute(dir.path().join("desktop")).unwrap();
    let mut session = Session::new(
        socket,
        Target::Virtual {
            width: 96,
            height: 64,
        },
        || panic!("unexpected desktop callback"),
    )
    .unwrap();
    session.state.enable_desktop().unwrap();
    session
        .state
        .connect_workspace(0, &session.outputs[0].head, "Virtual-1")
        .unwrap();
    session.install_keyboard(Profile::desktop().prepare().unwrap());
    session.dispatch().unwrap();
    for (code, down) in [(125, true), (24, true), (24, false), (125, false)] {
        session.input(TestInput::Key(code, down, 1));
    }
    assert!(session.state.navigation_blocked());
    let (server, _peer) = UnixStream::pair().unwrap();
    session.admit_portal(server).unwrap();
    session.input(TestInput::Key(125, true, 2));
    session.input(TestInput::Key(42, true, 2));
    session.state.native_key(0, 31, true, 2, true, None);
    assert!(session.portal_attached());
    session.input(TestInput::Key(31, true, 2));
    assert!(!session.portal_attached());
    assert!(session.state.navigation_blocked());
    let (server, _replacement) = UnixStream::pair().unwrap();
    session.admit_portal(server).unwrap();
    session.input(TestInput::Key(31, true, 2));
    session.input(TestInput::Key(31, false, 2));
    session.input(TestInput::Key(42, false, 2));
    assert!(session.portal_attached());
    session.state.native_key(0, 38, true, 3, true, None);
    assert!(!session.locked());
    session.input(TestInput::Key(38, true, 4));
    assert!(session.locked());
    assert!(!session.portal_attached());
    assert!(session.needs_locker());
    assert_eq!(session.take_desktop_request(), None);
    for (code, down) in [
        (38, true),
        (38, false),
        (125, false),
        (125, true),
        (28, true),
        (28, false),
        (42, true),
        (16, true),
        (16, false),
        (42, false),
        (125, false),
    ] {
        session.input(TestInput::Key(code, down, 5));
    }
    assert!(session.needs_locker());
    assert_eq!(session.take_desktop_request(), None);
}

#[test]
fn repeat_and_invalid_argv_fail_before_publication() {
    let valid = Action::Spawn(Arc::from([String::from("foot")]));
    for (action, trigger) in [
        (valid, Trigger::Repeat),
        (Action::Quit, Trigger::Repeat),
        (Action::Close, Trigger::Repeat),
        (Action::StopSharing, Trigger::Repeat),
        (Action::StopSharing, Trigger::Release),
        (Action::Spawn(Arc::from([])), Trigger::Press),
        (Action::Spawn(Arc::from(["  ".into()])), Trigger::Press),
        (
            Action::Spawn(Arc::from(["foot".into(), "a\0b".into()])),
            Trigger::Release,
        ),
    ] {
        let config = profile(vec![Binding {
            action,
            ..shortcut(Key::Code(30), trigger)
        }]);
        assert!(config.prepare().is_err());
    }
}

#[test]
fn stop_cannot_be_rate_limited() {
    let binding = Binding {
        cooldown_ms: 1,
        ..super::shifted(31, Action::StopSharing)
    };
    assert!(profile(vec![binding]).prepare().is_err());
}

#[test]
fn held_close_does_not_follow_activation_and_cancelled_quit_never_fires() {
    let mut keys = keys(profile(vec![
        Binding {
            action: Action::Close,
            ..shortcut(Key::Code(16), Trigger::Release)
        },
        Binding {
            action: Action::Quit,
            ..shortcut(Key::Code(17), Trigger::Release)
        },
    ]));
    let now = Instant::now();
    let mods = ModifiersState::default();
    keys.focus(Some(1), mods);
    assert_eq!(keys.press(1, 16, DESKTOP, mods, None, now), Route::Consume);
    keys.focus(Some(2), mods);
    keys.focus(Some(1), mods);
    assert_eq!(keys.release(1, 16, false, DESKTOP, now), Route::Consume);
    for cancelled in [true, false] {
        assert_eq!(keys.press(1, 17, DESKTOP, mods, None, now), Route::Consume);
        if !cancelled {
            keys.revoke(1, 17);
        }
        assert_eq!(keys.release(1, 17, cancelled, DESKTOP, now), Route::Consume);
    }
    keys.press(1, 17, DESKTOP, mods, None, now);
    let Route::Release(intent) = keys.release(1, 17, false, DESKTOP, now) else {
        panic!("expected a deferred quit");
    };
    assert_eq!(intent.commit(Gate::Guarded(Scope::Desktop)), None);
}

#[test]
fn launches_keep_original_arguments_and_leave_room_for_quit() {
    let dir = tempfile::tempdir().unwrap();
    let socket = ListeningSocket::bind_absolute(dir.path().join("requests")).unwrap();
    let mut session = Session::new(
        socket,
        Target::Virtual {
            width: 96,
            height: 64,
        },
        || {},
    )
    .unwrap();
    session.state.enable_workspaces().unwrap();
    session
        .state
        .connect_workspace(0, &session.outputs[0].head, "Virtual-1")
        .unwrap();
    let argv: Arc<[String]> = Arc::from(["foot".into(), "a; $b".into(), "".into()]);
    let launch = Binding {
        action: Action::Spawn(argv.clone()),
        ..shortcut(Key::Code(30), Trigger::Release)
    };
    let quit = Binding {
        action: Action::Quit,
        ..shortcut(Key::Code(16), Trigger::Press)
    };
    session.install_keyboard(profile(vec![launch, quit.clone()]).prepare().unwrap());
    session.input(TestInput::Key(16, true, 1));
    session.input(TestInput::Key(16, false, 2));
    assert_eq!(session.take_desktop_request(), None, "unpresented output");
    session.dispatch().unwrap();
    session.state.native_key(1, 16, true, 3, true, None);
    assert_eq!(session.take_desktop_request(), None, "cancelled press");
    session.input(TestInput::Key(30, true, 4));
    let editor: Arc<[String]> = Arc::from(["editor".into()]);
    let next = Binding {
        action: Action::Spawn(editor.clone()),
        ..shortcut(Key::Code(30), Trigger::Press)
    };
    session.install_keyboard(profile(vec![next, quit]).prepare().unwrap());
    assert_eq!(session.take_desktop_request(), None);
    session.input(TestInput::Key(30, false, 5));
    for t in (6..46).step_by(2) {
        session.input(TestInput::Key(30, true, t));
        session.input(TestInput::Key(30, false, t + 1));
    }
    session.input(TestInput::Key(16, true, 46));
    session.input(TestInput::Key(16, false, 47));
    session.input(TestInput::Key(30, true, 48));
    session.input(TestInput::Key(30, false, 49));
    session.install_keyboard(profile(vec![]).prepare().unwrap());
    assert_eq!(session.take_desktop_request(), Some(Request::Spawn(argv)));
    let mut launches = 1;
    while let Some(request) = session.take_desktop_request() {
        if request == Request::Quit {
            assert_eq!(session.take_desktop_request(), None);
            assert!(launches > 1 && launches < 21);
            return;
        }
        assert_eq!(request, Request::Spawn(editor.clone()));
        launches += 1;
    }
    panic!("saturation lost the quit request");
}
