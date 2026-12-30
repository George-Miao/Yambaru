use std::sync::Arc;
use std::time::Instant;

use smithay::input::keyboard::ModifiersState;

use super::super::shortcut as logo;
use super::{
    Action, Binding, DESKTOP, Gate, OPEN, Profile, Request, Route, Scope, Trigger, keys, profile,
};

const APP: &str = "org.example.Private-App_1";
const PROGRAM: &str = "/private/helper";

fn assist(app_id: &str, argv: &[&str]) -> Action {
    Action::AssistWindow {
        app_id: app_id.into(),
        command: argv.iter().map(|arg| String::from(*arg)).collect(),
    }
}

#[test]
fn assistance_requires_an_exact_selector_and_absolute_literal_command() {
    let binding = |app_id: &str, argv: &[&str]| logo(30, assist(app_id, argv));
    profile(vec![binding(&"a".repeat(255), &[PROGRAM, "", "$HOME"])])
        .prepare()
        .unwrap();
    for invalid in [
        binding("", &[PROGRAM]),
        binding("org.example.*", &[PROGRAM]),
        binding("Privaté", &[PROGRAM]),
        binding(&"a".repeat(256), &[PROGRAM]),
        binding(APP, &[]),
        binding(APP, &[" "]),
        binding(APP, &["helper"]),
        binding(APP, &["./helper"]),
        binding(APP, &[PROGRAM, "a\0b"]),
    ] {
        let error = profile(vec![invalid]).prepare().unwrap_err();
        assert!(!error.to_string().contains(APP));
        assert!(!error.to_string().contains(PROGRAM));
    }
}

#[test]
fn assistance_requires_a_reachable_base_press_with_super() {
    let binding = logo(30, assist(APP, &[PROGRAM]));
    for (trigger, cooldown_ms) in [
        (Trigger::Release, 0),
        (Trigger::Repeat, 0),
        (Trigger::Press, 1),
    ] {
        let invalid = Binding {
            trigger,
            cooldown_ms,
            ..binding.clone()
        };
        assert!(profile(vec![invalid]).prepare().is_err());
    }
    let plain = Binding {
        modifiers: Default::default(),
        ..binding.clone()
    };
    assert!(profile(vec![plain]).prepare().is_err());
    let unreachable = Profile {
        options: vec!["altwin:alt_win".into()],
        ..profile(vec![binding.clone()])
    };
    assert!(unreachable.prepare().is_err());
    let nested = Profile {
        modes: [("Arrange".into(), vec![binding])].into(),
        ..profile(vec![logo(32, Action::EnterMode("Arrange".into()))])
    };
    assert!(nested.prepare().is_err());
}

#[test]
fn guide_and_debug_do_not_expose_the_assisted_app_or_helper() {
    let command: Arc<[String]> = Arc::from([PROGRAM.into(), "secret-argument".into()]);
    let request = Request::Assist {
        id: 1,
        command: command.clone(),
    };
    let action = Action::AssistWindow {
        app_id: APP.into(),
        command,
    };
    let config = profile(vec![logo(30, action.clone())]);
    let debug = format!(
        "{config:?} {action:?} {request:?} {:?}",
        config.clone().prepare().unwrap()
    );
    for private in [APP, PROGRAM, "secret-argument"] {
        assert!(!debug.contains(private));
    }
    let keys = keys(config);
    assert_eq!(keys.guide(0).row(0).unwrap().title, "Assist focused window");
    assert_eq!(keys.global_trigger(APP, "assist-window"), None);
}

#[test]
fn only_an_open_desktop_can_fire_assistance_not_the_public_workspace_lab() {
    let action = assist(APP, &[PROGRAM]);
    let mut keys = keys(profile(vec![logo(30, action.clone())]));
    let now = Instant::now();
    let mods = ModifiersState {
        logo: true,
        ..Default::default()
    };
    assert_eq!(
        keys.press(1, 125, DESKTOP, Default::default(), None, now),
        Route::Forward
    );
    for (gate, down, up) in [
        (OPEN, Route::Forward, Route::Forward),
        (Gate::Open(Scope::Plain), Route::Forward, Route::Forward),
        (Gate::Locker, Route::Forward, Route::Forward),
        (Gate::InhibitedDesktop, Route::Forward, Route::Forward),
        (Gate::Scratchpad, Route::Consume, Route::Consume),
        (Gate::BlockedDesktop, Route::Consume, Route::Consume),
        (
            Gate::Guarded(Scope::Desktop),
            Route::Consume,
            Route::Consume,
        ),
        (DESKTOP, Route::Fire(action), Route::Consume),
    ] {
        assert_eq!(keys.press(1, 30, gate, mods, None, now), down);
        assert!(!keys.accepts(1, 30, true));
        assert_eq!(keys.deadline(), None);
        assert_eq!(keys.release(1, 30, false, DESKTOP, now), up);
    }
}

#[test]
fn latched_or_swallowed_modifiers_and_a_pending_profile_cannot_grant_assistance() {
    let mut keys = keys(profile(vec![logo(30, assist(APP, &[PROGRAM]))]));
    let now = Instant::now();
    let mods = ModifiersState {
        logo: true,
        ..Default::default()
    };
    let denied = |keys: &mut super::Keys| {
        assert_eq!(keys.press(1, 30, DESKTOP, mods, None, now), Route::Consume);
        assert_eq!(keys.release(1, 30, false, DESKTOP, now), Route::Consume);
    };
    denied(&mut keys);
    keys.press(1, 125, DESKTOP, Default::default(), None, now);
    keys.press(1, 56, Gate::BlockedDesktop, mods, None, now);
    denied(&mut keys);
    keys.release(1, 56, false, DESKTOP, now);
    keys.install(Profile::default().prepare().unwrap());
    denied(&mut keys);
}
