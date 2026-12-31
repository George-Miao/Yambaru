use std::time::Instant;

use yambaru_core::WindowId;

use super::{
    Action, Binding, DESKTOP, Gate, Key, OPEN, Profile, Request, Route, Scope, Trigger, keys,
    profile, shortcut,
};

fn replace() -> Binding {
    Binding {
        action: Action::ReplaceTerminal {
            app_id: "org.private.Terminal".into(),
            command: ["private-program".into(), "private-argument".into()].into(),
        },
        ..shortcut(Key::Code(21), Trigger::Press)
    }
}

#[test]
fn replacement_fires_once_only_on_an_open_desktop() {
    let mut keys = keys(profile(vec![replace()]));
    let now = Instant::now();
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
        (DESKTOP, Route::Fire(replace().action), Route::Consume),
    ] {
        assert_eq!(keys.press(1, 21, gate, Default::default(), None, now), down);
        assert!(!keys.accepts(1, 21, true));
        assert_eq!(keys.deadline(), None);
        assert_eq!(keys.release(1, 21, false, DESKTOP, now), up);
    }
}

#[test]
fn mode_and_base_keep_the_selector_and_command_private() {
    let enter = Binding {
        action: Action::EnterMode("Tools".into()),
        ..shortcut(Key::Code(32), Trigger::Press)
    };
    let config = Profile {
        modes: [("Tools".into(), vec![replace()])].into(),
        ..profile(vec![replace(), enter])
    };
    let Action::ReplaceTerminal { app_id, command } = replace().action else {
        unreachable!()
    };
    let request = Request::ReplaceTerminal {
        window: WindowId::new(1, 2, 3),
        command,
    };
    let prepared = config.clone().prepare().unwrap();
    assert!(!prepared.can_recover_scratchpad());
    assert!(!prepared.has_global_shortcuts());
    let debug = format!("{config:?} {prepared:?} {request:?} {:?}", replace().action);
    assert!(!debug.contains(&*app_id) && !debug.contains("private-"));
    let keys = keys(config);
    assert_eq!(keys.global_trigger(&app_id, "replace-terminal"), None);
    let mode = keys.mode(0, "Tools").unwrap();
    assert_eq!(mode.action(21, Default::default()), Some(replace().action));
    for mut guide in [keys.guide(0), mode.guide()] {
        assert_eq!(guide.row(0).unwrap().title, "Replace focused terminal");
        for ch in "private".chars() {
            assert!(guide.input(30, Some(ch)));
        }
        assert_eq!(guide.len(), 0);
    }
}
