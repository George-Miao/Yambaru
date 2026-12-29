use std::io;
use std::time::Instant;

use smithay::input::keyboard::{Layout, ModifiersState};
use smithay::reexports::wayland_server::ListeningSocket;

use super::super::{Guide, GuideRow, search_char};
use super::{
    Action, Binding, DESKTOP, Key, Keys, Masks, Profile, Route, SUPER, Session, Target, Trigger,
    keys, profile, scratchpad, shortcut,
};

fn rows(guide: &Guide) -> impl Iterator<Item = &GuideRow> {
    (0..guide.len()).map(|i| guide.row(i).unwrap())
}

fn find<'a>(guide: &'a Guide, mode: &str, chord: &str) -> &'a GuideRow {
    rows(guide)
        .find(|row| row.mode == mode && row.keys == chord)
        .unwrap()
}

#[test]
fn physical_keys_and_search_follow_the_live_xkb_group_but_aliases_require_a_match() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("catalog")).unwrap();
    let mut session = Session::new(listener, Target::Headless, || {}).unwrap();
    let state = &mut session.state;
    let keyboard = state.keyboard.clone();
    let mut keys = keyboard.with_xkb_state(state, |ctx| Keys::new(&ctx));
    let config = profile(vec![
        super::super::shortcut(59, Action::ShortcutHelp),
        super::super::shifted(21, Action::ToggleGrid),
        Binding {
            label: Some("Change language".into()),
            ..shortcut(Key::Symbol("udiaeresis".into()), Trigger::Release)
        },
    ]);
    keys.install(config.prepare().unwrap());
    keys.apply(true, keyboard.with_xkb_state(state, Masks::read))
        .unwrap()
        .apply(state);
    for (group, chord, plain, shifted) in [
        (0, "Super+Shift+Y", 'y', 'Y'),
        (1, "Super+Shift+Z", 'z', 'Z'),
    ] {
        keyboard.with_xkb_state(state, |mut ctx| ctx.set_layout(Layout(group)));
        let guide = keys.guide(keyboard.modifier_state().serialized.layout_effective);
        assert_eq!(find(&guide, "Desktop", chord).title, "Toggle grid");
        if group == 0 {
            assert!(!rows(&guide).any(|row| row.title == "Change language"));
        } else {
            let row = find(&guide, "Desktop", "Ü");
            assert_eq!(row.title, "Change language");
            assert_eq!(row.trigger, Trigger::Release);
        }
        for (code, shift, expected) in [
            (21, false, Some(plain)),
            (21, true, Some(shifted)),
            (57, false, Some(' ')),
            (28, false, None),
            (59, false, None),
        ] {
            assert_eq!(
                keyboard.with_xkb_state(state, |ctx| search_char(ctx, code, shift)),
                expected
            );
        }
    }
}

#[test]
fn replacing_entries_removes_their_modes_and_keeps_only_reachable_chords() {
    let mut keys = keys(Profile {
        layouts: vec!["us".into(), "de".into()],
        ..Profile::desktop()
    });
    let before = keys.guide(0);
    assert_eq!(
        find(&before, "Desktop", "Super+Enter").title,
        "Open terminal"
    );
    assert_eq!(find(&before, "Desktop", "Super+F1").trigger, Trigger::Press);
    assert_eq!(find(&before, "Switcher", "Alt").trigger, Trigger::Release);
    for chord in [
        "Alt+Shift+Tab",
        "Alt+Ctrl+Shift+Tab",
        "Alt+Super+Shift+Tab",
        "Alt+Shift+`",
    ] {
        assert!(find(&before, "Desktop", chord).title.contains("reverse"));
    }
    assert!(rows(&before).any(|row| row.mode == "Picker" && row.keys == "C"));
    assert!(rows(&before).any(|row| row.mode == "Overview" && row.keys == "Enter"));
    let next = Profile {
        options: vec!["lv3:alt_switch".into()],
        default_switches: true,
        ..profile(vec![
            super::super::shortcut(60, Action::ShortcutHelp),
            super::super::shortcut(25, Action::ScreenshotOutput),
            Binding {
                action: Action::Lock,
                ..shortcut(Key::Code(102), Trigger::Press)
            },
            shortcut(Key::Code(19), Trigger::Repeat),
        ])
    };
    keys.install(next.prepare().unwrap());
    keys.apply(true, Masks::default());
    let after = keys.guide(0);
    assert_eq!(
        find(&after, "Desktop", "Super+F2").title,
        "Show shortcut help"
    );
    assert_eq!(find(&after, "Desktop", "R").trigger, Trigger::Repeat);
    assert!(rows(&after).any(|row| row.mode == "Help" && row.keys == "Escape"));
    assert!(!rows(&after).any(|row| {
        matches!(row.mode, "Overview" | "Switcher" | "Picker")
            || matches!(row.keys.as_str(), "Super+F1" | "Super+Enter")
            || (row.mode == "Help" && row.keys == "Home")
    }));
}

#[test]
fn command_and_scratchpad_metadata_never_become_searchable() {
    let mut config = Profile {
        layouts: vec!["us".into()],
        ..Profile::desktop()
    };
    let bindings = config.bindings.as_mut().unwrap();
    bindings.push(super::super::shortcut(
        49,
        scratchpad("private-name", &["/private/bin", "private-arg"]),
    ));
    bindings.push(Binding {
        action: Action::Spawn(["/private/program".into(), "private-flag".into()].into()),
        ..shortcut(Key::Code(30), Trigger::Release)
    });
    bindings.push(Binding {
        label: Some("Read notes".into()),
        action: Action::Spawn(["/private/editor".into()].into()),
        ..shortcut(Key::Code(18), Trigger::Press)
    });
    let prepared = config.prepare().unwrap();
    let debug = format!("{prepared:?}");
    assert!(!debug.contains("Read notes") && !debug.contains("private-"));
    let mut keys = Keys::default();
    keys.install(prepared);
    keys.apply(true, Masks::default());
    let guide = keys.guide(0);
    assert_eq!(find(&guide, "Desktop", "E").title, "Read notes");
    assert_eq!(find(&guide, "Desktop", "A").title, "Run command");
    assert_eq!(
        find(&guide, "Desktop", "Super+N").title,
        "Toggle named scratchpad"
    );
    assert!(!rows(&guide).any(|row| row.title.contains("private") || row.keys.contains("private")));
}

#[test]
fn label_validation_counts_bytes_and_does_not_echo_private_input() {
    let config = |label: &str| {
        profile(vec![Binding {
            label: Some(label.into()),
            ..shortcut(Key::Code(30), Trigger::Press)
        }])
    };
    let longest = "é".repeat(48);
    assert_eq!(
        find(&keys(config(&longest)).guide(0), "Desktop", "A").title,
        longest
    );
    for invalid in [
        "",
        " secret",
        "secret\u{2003}",
        "secret\tinside",
        "secret\u{85}inside",
        &format!("{longest}x"),
    ] {
        let error = config(invalid).prepare().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(!error.to_string().contains("secret"));
    }
}

#[test]
fn a_new_label_updates_the_guide_without_resetting_the_cooldown() {
    let config = |label: &str| {
        profile(vec![Binding {
            action: Action::ShortcutHelp,
            modifiers: SUPER,
            cooldown_ms: 500,
            label: Some(label.into()),
            ..shortcut(Key::Code(59), Trigger::Press)
        }])
    };
    let mut keys = keys(config("Bindings"));
    let now = Instant::now();
    let mods = ModifiersState {
        logo: true,
        ..Default::default()
    };
    assert_eq!(
        keys.press(1, 59, DESKTOP, mods, None, now),
        Route::Fire(Action::ShortcutHelp)
    );
    keys.release(1, 59, false, DESKTOP, now);
    keys.install(config("Quick reference").prepare().unwrap());
    keys.apply(true, Masks::default());
    assert_eq!(
        find(&keys.guide(0), "Desktop", "Super+F1").title,
        "Quick reference"
    );
    assert_eq!(keys.press(1, 59, DESKTOP, mods, None, now), Route::Consume);
}
