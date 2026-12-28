use yambaru_wayland::keyboard::Request;

use super::{
    A, Action, Binding, Client, Event, GREEN, Input, Key, Match, Modifiers, Motion, Profile, RED,
    SHIFT, SUPER, Server, Trigger, editor, install, keys, pair, pixel, run, send, tap, window,
};
use crate::{BLUE, reset};

const Q: u32 = 16;
const ENTER: u32 = 28;
const SPACE: u32 = 57;
const PAGE_UP: u32 = 104;
const PAGE_DOWN: u32 = 109;

fn request(server: &Server) -> Option<Request> {
    server.call(|s| s.take_desktop_request())
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn close_targets_only_the_uninhibited_keyboard_owner() {
    run(
        "keyboard::actions::close_targets_only_the_uninhibited_keyboard_owner",
        |runtime, server| {
            install(server, Profile::desktop());
            let mut peer = editor(runtime, server, RED);
            let mut app = editor(runtime, server, GREEN);
            peer.expect(Event::KeyboardFocus(false));
            server.input(Motion(120., 240., 1));
            app.client.inhibit_shortcuts().unwrap();
            app.expect(Event::ShortcutsInhibited(true));
            server.input(Key(SUPER, true, 2));
            tap(server, Q, 3);
            server.input(Key(SHIFT, true, 5));
            tap(server, Q, 6);
            server.input(Key(SHIFT, false, 8));
            keys(
                &mut app,
                &[
                    (SUPER, true, 2),
                    (Q, true, 3),
                    (Q, false, 4),
                    (SHIFT, true, 5),
                    (Q, true, 6),
                    (Q, false, 7),
                    (SHIFT, false, 8),
                ],
            );
            assert!(!app.pending.contains(&Event::Close));
            assert_eq!(request(server), None);

            // The pointer is over the other window. The focused client may
            // decline a close and must remain able to receive ordinary keys.
            app.client.release_shortcuts().unwrap();
            app.sync();
            server.input(Key(Q, true, 9));
            app.expect(Event::Close);
            server.input(Key(Q, true, 10));
            server.input(Key(SUPER, false, 11));
            server.input(Key(Q, false, 12));
            keys(&mut app, &[(SUPER, false, 11)]);
            tap(server, A, 13);
            pair(&mut app, A, 13);
            keys(&mut peer, &[]);
            for client in [&app, &peer] {
                assert!(!client.pending.contains(&Event::Close), "{}", client.name);
            }
            assert_eq!(request(server), None);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn empty_tail_can_launch_and_return_on_the_keyboard_output() {
    run(
        "keyboard::actions::empty_tail_can_launch_and_return_on_the_keyboard_output",
        |runtime, server| {
            install(server, Profile::desktop());
            let mut dock = window(runtime, server, 1, "Dock", BLUE);
            let mut app = editor(runtime, server, RED);
            dock.expect(Event::KeyboardFocus(false));
            server.input(Motion(800., 240., 1));
            dock.expect(Event::PointerEnter { x: 160., y: 240. });
            reset(&mut dock);
            server.input(Key(SUPER, true, 2));
            server.refresh(|s| {
                s.input(Key(PAGE_DOWN, true, 3));
                // A new command cannot use a destination not yet presented.
                s.input(Key(ENTER, true, 4));
            });
            server.input(Key(ENTER, false, 5));
            server.input(Key(PAGE_DOWN, false, 6));
            app.expect(Event::KeyboardFocus(false));
            app.take("left workspace", |e| matches!(e, Event::LeftOutput(_)));
            keys(&mut app, &[(SUPER, true, 2)]);
            assert_eq!(request(server), None);
            server.call(|s| {
                assert_ne!(pixel(s, 0, 160, 240), RED);
                // The 1.5x head paints the pointer at (240, 360).
                assert_eq!(pixel(s, 1, 120, 360), BLUE);
            });

            server.input(Key(ENTER, true, 7));
            assert!(matches!(request(server), Some(Request::Spawn(argv)) if *argv == ["foot"]));
            server.input(Key(ENTER, false, 8));
            server.refresh(|s| s.input(Key(PAGE_UP, true, 9)));
            app.output();
            app.expect(Event::KeyboardFocus(true));
            app.expect(Event::EnterKey(SUPER));
            server.input(Key(PAGE_UP, false, 10));
            server.input(Key(SUPER, false, 11));
            keys(&mut app, &[(SUPER, false, 11)]);
            assert!(!app.pending.iter().any(|e| matches!(e, Event::EnterKey(_))));
            tap(server, A, 12);
            pair(&mut app, A, 12);
            keys(&mut dock, &[]);
            assert!(
                !dock
                    .pending
                    .iter()
                    .any(|e| matches!(e, Event::KeyboardFocus(_) | Event::LeftOutput(_)))
            );
            server.call(|s| assert_eq!(pixel(s, 0, 160, 240), RED));
            assert_eq!(request(server), None);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn toggle_stacks_clients_then_restores_the_scrolled_strip() {
    run(
        "keyboard::actions::toggle_stacks_clients_then_restores_the_scrolled_strip",
        |runtime, server| {
            install(server, Profile::desktop());
            let _left = window(runtime, server, 0, "Left", RED);
            let mut middle = window(runtime, server, 0, "Middle", GREEN);
            let mut right = window(runtime, server, 0, "Right", BLUE);
            right.expect(Event::KeyboardFocus(true));
            reset(&mut middle);
            reset(&mut right);
            let colors = || {
                server
                    .call(|s| [(100, 120), (400, 120), (400, 360)].map(|(x, y)| pixel(s, 0, x, y)))
            };
            let strip = colors();
            assert_eq!(strip, [GREEN, BLUE, BLUE]);
            server.input(Key(SUPER, true, 1));
            for (time, height, expected) in [(2, 240, [RED, GREEN, BLUE]), (4, 480, strip)] {
                tap(server, SPACE, time);
                // Submit both resizes before waiting for either frame. A
                // configure alone does not show what the user actually saw.
                let resize = |app: &mut Client, color| {
                    app.configure(320, height);
                    assert!(app.client.ack_configure());
                    app.client.commit_acked(320, height, color).unwrap()
                };
                let green = resize(&mut middle, GREEN);
                let blue = resize(&mut right, BLUE);
                middle.expect(Event::Frame(green));
                right.expect(Event::Frame(blue));
                assert_eq!(colors(), expected);
            }
            server.input(Key(SUPER, false, 6));
            keys(&mut right, &[(SUPER, true, 1), (SUPER, false, 6)]);
            keys(&mut middle, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn release_preserves_argv_but_not_revoked_authority() {
    run(
        "keyboard::actions::release_preserves_argv_but_not_revoked_authority",
        |runtime, server| {
            let bind = |action| Profile {
                bindings: Some(vec![Binding {
                    key: Match::Code(ENTER),
                    modifiers: Modifiers::default(),
                    action,
                    trigger: Trigger::Release,
                    cooldown_ms: 0,
                }]),
                ..Profile::default()
            };
            let argv = ["foot", "--title", "one two", "$HOME"];
            install(server, Profile::desktop());
            let mut app = editor(runtime, server, GREEN);
            // Publishing a release binding must not steal an application's
            // ordinary Return press, or turn a disconnect into a launch.
            server.input(Key(ENTER, true, 1));
            install(server, bind(Action::Spawn(argv.map(String::from).into())));
            server.input(Key(ENTER, false, 2));
            pair(&mut app, ENTER, 1);
            send(
                server,
                [true, false].map(|down| Input::Key {
                    device: 7,
                    code: ENTER,
                    down,
                    time: if down { 3 } else { 4 },
                    cancelled: !down,
                }),
            );
            assert_eq!(request(server), None);
            server.input(Key(ENTER, true, 5));
            install(server, bind(Action::Quit));
            assert_eq!(request(server), None);
            server.input(Key(ENTER, false, 6));
            assert!(matches!(request(server), Some(Request::Spawn(command)) if *command == argv));
            keys(&mut app, &[]);

            // Revoking shortcut authority even briefly retires the pending
            // quit. Neither its action nor an orphan key-up may escape.
            server.input(Key(ENTER, true, 7));
            app.client.inhibit_shortcuts().unwrap();
            app.expect(Event::ShortcutsInhibited(true));
            app.client.release_shortcuts().unwrap();
            app.sync();
            server.input(Key(ENTER, false, 8));
            keys(&mut app, &[]);
            assert_eq!(request(server), None);
            server.input(Key(ENTER, true, 9));
            assert_eq!(request(server), None);
            server.input(Key(ENTER, false, 10));
            assert_eq!(request(server), Some(Request::Quit));
            assert_eq!(request(server), None);
            keys(&mut app, &[]);
        },
    );
}
