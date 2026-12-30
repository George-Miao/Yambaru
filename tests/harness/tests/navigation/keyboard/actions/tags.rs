use yambaru_core::{Placement, Subscription};

use super::{
    A, Action, Binding, Event, GREEN, Key, Match, Modifiers, Motion, PAGE_DOWN, Profile, SUPER,
    Server, Trigger, change, desktop, editor, head, install, keys, pair, pixel, tap,
};

const TAG: u32 = 2;
const SUBSCRIBE: u32 = 3;
const OTHER_TAG: u32 = 4;
const OTHER_SUBSCRIBE: u32 = 5;

fn bindings(server: &Server) {
    let mut profile = Profile::desktop();
    let bind = |code, action| Binding {
        key: Match::Code(code),
        modifiers: Modifiers {
            logo: true,
            ..Modifiers::default()
        },
        action,
        trigger: Trigger::Press,
        cooldown_ms: 0,
        label: None,
    };
    let entries = profile.bindings.as_mut().unwrap();
    for (tag, subscribe, name) in [
        (TAG, SUBSCRIBE, "studio"),
        (OTHER_TAG, OTHER_SUBSCRIBE, "Studio"),
    ] {
        entries.extend([
            bind(tag, Action::ToggleWindowTag(name.into())),
            bind(subscribe, Action::ToggleWorkspaceSubscription(name.into())),
        ]);
    }
    install(server, profile);
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn borrowed_tile_loses_input_only_after_the_last_match() {
    desktop(
        "keyboard::actions::tags::borrowed_tile_loses_input_only_after_the_last_match",
        |runtime, server| {
            bindings(server);
            let mut app = editor(runtime, server, GREEN);
            let (output, home, subscriber, window) = server.call(|s| {
                let (output, home) = head(s, 0);
                let d = s.workspace_scene().unwrap().desktop();
                let subscriber = d.list(output).unwrap()[1];
                (output, home, subscriber, d.focused(home).unwrap())
            });
            let tile = |workspace| {
                server.call(move |s| {
                    let d = s.workspace_scene().unwrap().desktop();
                    assert_eq!(head(s, 0), (output, workspace));
                    assert_eq!(d.home(window), Some(home));
                    assert!(d.members(workspace).eq([window]));
                    let owner = s.workspace_keyboard().unwrap().1.unwrap();
                    assert_eq!(owner.placement, Placement { window, workspace });
                    assert_eq!(pixel(s, 0, 160, 240), GREEN);
                });
            };
            server.input(Motion(800., 240., 1));
            server.input(Key(SUPER, true, 2));
            change(server, TAG, 3);
            change(server, OTHER_TAG, 5);
            change(server, PAGE_DOWN, 7);
            app.expect(Event::KeyboardFocus(false));
            app.take("left home", |e| matches!(e, Event::LeftOutput(_)));
            keys(&mut app, &[(SUPER, true, 2)]);

            change(server, SUBSCRIBE, 9);
            app.output();
            app.expect(Event::KeyboardFocus(true));
            app.expect(Event::EnterKey(SUPER));
            assert!(!app.pending.iter().any(|e| matches!(e, Event::EnterKey(_))));
            tile(subscriber);
            change(server, OTHER_SUBSCRIBE, 11);
            tile(subscriber);
            change(server, SUBSCRIBE, 13);
            server.input(Key(SUPER, false, 15));
            keys(&mut app, &[(SUPER, false, 15)]);
            tile(subscriber);
            tap(server, A, 16);
            pair(&mut app, A, 16);

            // Untagging the borrowed tile leaves the saved subscriber empty.
            server.input(Key(SUPER, true, 18));
            change(server, OTHER_TAG, 19);
            app.expect(Event::KeyboardFocus(false));
            app.take("left subscriber", |e| matches!(e, Event::LeftOutput(_)));
            server.input(Key(SUPER, false, 21));
            tap(server, A, 22);
            keys(&mut app, &[(SUPER, true, 18)]);
            server.call(move |s| {
                let d = s.workspace_scene().unwrap().desktop();
                assert_eq!(head(s, 0), (output, subscriber));
                let saved = [("Studio", Subscription::Saved)];
                assert!(d.subscriptions(subscriber).eq(saved));
                assert!(d.tags(window).eq(["studio"]));
                assert_eq!(d.members(subscriber).next(), None);
                assert_eq!(s.workspace_keyboard(), Some((output, None)));
                assert_ne!(pixel(s, 0, 160, 240), GREEN);
            });

            // Removing its last saved subscription retires the workspace.
            server.input(Key(SUPER, true, 24));
            change(server, OTHER_SUBSCRIBE, 25);
            server.input(Key(SUPER, false, 27));
            app.expect(Event::KeyboardFocus(true));
            tile(home);
        },
    );
}
