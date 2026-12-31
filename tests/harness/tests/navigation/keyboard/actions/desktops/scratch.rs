use super::super::click;
use super::{
    A, Action, BLUE, Binding, Event, GREEN, Key, Match, Modifiers, Motion, PAGE_DOWN, PAGE_UP,
    Profile, RED, SUPER, Server, Trigger, change, desktop, editor, head, install, keys, pair,
    pixel, reset, resize, tap,
};

const Y: u32 = 21;

fn install_toggle(server: &Server) {
    let mut profile = Profile::desktop();
    profile.bindings.as_mut().unwrap().push(Binding {
        key: Match::Code(Y),
        modifiers: Modifiers {
            logo: true,
            ..Modifiers::default()
        },
        action: Action::ToggleScratchWorkspace,
        trigger: Trigger::Press,
        cooldown_ms: 0,
        label: None,
    });
    install(server, profile);
}

fn toggle(server: &Server, t: u32) {
    server.input(Key(SUPER, true, t));
    change(server, Y, t + 1);
    server.input(Key(SUPER, false, t + 3));
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn tiled_pages_keep_their_own_focus() {
    desktop(
        "keyboard::actions::desktops::scratch::tiled_pages_keep_their_own_focus",
        |runtime, server| {
            install_toggle(server);
            server.input(Motion(160., 240., 1));
            let mut home = editor(runtime, server, RED);
            let (output, origin) = server.call(|s| head(s, 0));
            let tail = server
                .call(move |s| s.workspace_scene().unwrap().desktop().list(output).unwrap()[1]);
            toggle(server, 2);
            home.expect(Event::KeyboardFocus(false));
            let scratch = server.call(move |s| {
                let active = head(s, 0).1;
                assert_eq!(s.workspace_keyboard(), Some((output, None)));
                assert_eq!(
                    s.workspace_scene().unwrap().desktop().list(output).unwrap(),
                    &[origin, active, tail]
                );
                active
            });
            let mut first = editor(runtime, server, BLUE);
            let mut next = editor(runtime, server, GREEN);
            first.expect(Event::KeyboardFocus(false));
            click(server, 120., 7);
            next.expect(Event::KeyboardFocus(false));
            first.expect(Event::KeyboardFocus(true));
            toggle(server, 11);
            first.expect(Event::KeyboardFocus(false));
            home.expect(Event::KeyboardFocus(true));
            reset(&mut home);
            tap(server, A, 15);
            pair(&mut home, A, 15);
            toggle(server, 17);
            home.expect(Event::KeyboardFocus(false));
            first.expect(Event::KeyboardFocus(true));
            server.call(move |s| {
                assert_eq!(s.displayed_workspace(output).unwrap().0, scratch);
                assert_eq!(pixel(s, 0, 120, 120), BLUE);
                assert_eq!(pixel(s, 0, 500, 120), GREEN);
                assert_eq!(
                    s.workspace_scene().unwrap().desktop().list(output).unwrap(),
                    &[origin, scratch, tail]
                );
            });
            reset(&mut first);
            reset(&mut next);
            tap(server, A, 22);
            pair(&mut first, A, 22);
            keys(&mut next, &[]);
            // Losing the binding cannot make mapped clients inaccessible.
            toggle(server, 24);
            home.expect(Event::KeyboardFocus(true));
            first.expect(Event::KeyboardFocus(false));
            install(server, Profile::desktop());
            server.input(Key(SUPER, true, 28));
            change(server, PAGE_DOWN, 29);
            first.expect(Event::KeyboardFocus(true));
            change(server, PAGE_UP, 31);
            server.input(Key(SUPER, false, 33));
            home.expect(Event::KeyboardFocus(true));
            assert_eq!(server.call(|s| head(s, 0)), (output, origin));
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn toggle_and_prune_leave_peers_alone() {
    desktop(
        "keyboard::actions::desktops::scratch::toggle_and_prune_leave_peers_alone",
        |runtime, server| {
            let [mut home, mut dock] = super::groups::applications(runtime, server);
            super::groups::group(server, Some("Desk"));
            install_toggle(server);
            server.input(Motion(800., 240., 2));
            reset(&mut dock);
            let [(output, origin), peer] = server.call(|s| [head(s, 0), head(s, 1)]);
            let tail = server
                .call(move |s| s.workspace_scene().unwrap().desktop().list(output).unwrap()[1]);
            let check = move |empty| {
                server.call(move |s| {
                    assert_eq!(head(s, 1), peer);
                    assert_eq!(pixel(s, 1, 120, 360), BLUE);
                    let list = s.workspace_scene().unwrap().desktop().list(output).unwrap();
                    let active = s.displayed_workspace(output).unwrap().0;
                    if empty {
                        assert_eq!(list, &[origin, active, tail]);
                        assert_eq!(s.workspace_keyboard(), Some((output, None)));
                    } else {
                        assert_eq!(active, origin);
                        assert_eq!(list, &[origin, tail]);
                    }
                })
            };
            toggle(server, 2);
            home.expect(Event::KeyboardFocus(false));
            check(true);
            toggle(server, 6);
            home.expect(Event::KeyboardFocus(true));
            check(false);
            toggle(server, 10);
            home.expect(Event::KeyboardFocus(false));
            check(true);
            let scratch = editor(runtime, server, GREEN);
            drop(scratch);
            home.expect(Event::KeyboardFocus(true));
            check(false);
            reset(&mut home);
            tap(server, A, 15);
            pair(&mut home, A, 15);
            keys(&mut dock, &[]);
            assert!(
                !dock
                    .pending
                    .iter()
                    .any(|e| matches!(e, Event::KeyboardFocus(_) | Event::LeftOutput(_)))
            );
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn sticky_focus_is_local_to_each_page() {
    desktop(
        "keyboard::actions::desktops::scratch::sticky_focus_is_local_to_each_page",
        |runtime, server| {
            use super::SHIFT;

            install_toggle(server);
            let mut home = editor(runtime, server, RED);
            let mut sticky = editor(runtime, server, GREEN);
            home.expect(Event::KeyboardFocus(false));
            server.input(Key(SUPER, true, 1));
            server.input(Key(SHIFT, true, 2));
            tap(server, 20, 3);
            server.input(Key(SHIFT, false, 5));
            server.input(Key(SUPER, false, 6));
            click(server, 120., 7);
            sticky.expect(Event::KeyboardFocus(false));
            home.expect(Event::KeyboardFocus(true));
            server.input(Key(SUPER, true, 11));
            tap(server, Y, 12);
            resize([(&mut sticky, GREEN, 320, 360)]);
            sticky.expect(Event::KeyboardFocus(true));
            home.expect(Event::KeyboardFocus(false));
            server.input(Key(SUPER, false, 14));
            reset(&mut sticky);
            tap(server, A, 15);
            pair(&mut sticky, A, 15);
            server.input(Key(SUPER, true, 17));
            tap(server, Y, 18);
            resize([(&mut sticky, GREEN, 320, 480)]);
            server.input(Key(SUPER, false, 20));
            home.expect(Event::KeyboardFocus(true));
            sticky.expect(Event::KeyboardFocus(false));
            reset(&mut home);
            reset(&mut sticky);
            tap(server, A, 21);
            pair(&mut home, A, 21);
            keys(&mut sticky, &[]);
        },
    );
}
