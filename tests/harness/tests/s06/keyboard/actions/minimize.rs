use yambaru_core::Subscription;

use super::expansion::{View, accept};
use super::{
    A, BLUE, BTN_LEFT, Button, Client, Event, GREEN, Key, Motion, Profile, RED, SHIFT, SUPER,
    Server, Surface, click, desktop, editor, head, install, keys, pair, pixel, reset, tap, window,
};

const H: u32 = 35;

fn restore(server: &Server, app: &mut Client, time: u32) {
    server.input(Key(SUPER, true, time));
    server.input(Key(SHIFT, true, time + 1));
    server.refresh(move |s| {
        s.input(Key(H, true, time + 2));
        // The incoming owner must not receive this pair before its placement
        // has reached the display.
        s.input(Key(A, true, time + 3));
        s.input(Key(A, false, time + 4));
    });
    app.expect(Event::KeyboardFocus(true));
    app.expect(Event::EnterKey(SUPER));
    app.expect(Event::EnterKey(SHIFT));
    // Repeating the down after presentation must not pop a second window.
    server.input(Key(H, true, time + 5));
    server.input(Key(SHIFT, false, time + 6));
    server.input(Key(SUPER, false, time + 7));
    server.input(Key(H, false, time + 8));
    keys(app, &[(SHIFT, false, time + 6), (SUPER, false, time + 7)]);
    assert!(!app.pending.iter().any(|e| matches!(e, Event::EnterKey(_))));
    tap(server, A, time + 9);
    pair(app, A, time + 9);
    assert!(app.client.keyboard_focus().is_some());
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn shared_fullscreen_returns_on_the_keyboard_output_without_focus() {
    desktop(
        "keyboard::actions::minimize::shared_fullscreen_returns_on_the_keyboard_output_without_focus",
        |runtime, server| {
            let mut app = editor(runtime, server, GREEN);
            app.client.shell().1.set_fullscreen(None);
            app.sync();
            accept(&mut app, View::Fullscreen);
            server.refresh(|s| {
                let owner = s.workspace_keyboard().unwrap().1.unwrap();
                let (_, preview) = head(s, 1);
                s.workspace_subscribe(preview, "docs", Subscription::Saved)
                    .unwrap();
                s.workspace_share(owner.placement.window, "docs").unwrap();
            });
            app.output();
            server.input(Motion(800., 120., 1));
            reset(&mut app);
            let pages = || server.call(|s| [head(s, 0), head(s, 1)]);
            let start = pages();
            let colors = || {
                server.call(|s| {
                    [
                        pixel(s, 0, 15, 15),
                        pixel(s, 0, 540, 120),
                        pixel(s, 1, 240, 360),
                    ]
                })
            };
            assert_eq!(colors(), [BLUE; 3]);
            server.input(Key(SUPER, true, 2));
            server.refresh(|s| s.input(Key(H, true, 3)));
            app.expect(Event::KeyboardFocus(false));
            server.input(Key(SUPER, false, 4));
            server.input(Key(H, false, 5));
            tap(server, A, 6);
            keys(&mut app, &[(SUPER, true, 2)]);
            assert_eq!(app.client.keyboard_focus(), None);
            assert!(!colors().contains(&BLUE));
            assert_eq!(pages(), start);

            restore(server, &mut app, 8);
            assert!(app.client.fullscreen_configured());
            assert_eq!(colors(), [BLUE; 3]);
            assert_eq!(pages(), start);
            assert!(!app.pending.contains(&Event::PreferredScale(180)));
        },
    );
}

fn request(app: &mut Client) {
    app.client.shell().1.set_minimized();
    app.sync();
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn only_the_focused_root_can_minimize_and_restore_is_last_in_first_out() {
    desktop(
        "keyboard::actions::minimize::only_the_focused_root_can_minimize_and_restore_is_last_in_first_out",
        |runtime, server| {
            let mut peer = window(runtime, server, 0, "Peer", RED);
            let mut app = editor(runtime, server, GREEN);
            peer.expect(Event::KeyboardFocus(false));
            reset(&mut peer);
            server.input(Motion(100., 240., 1));
            request(&mut peer);
            peer.client.request_frame().unwrap();
            peer.expect(Event::Frame(0));
            tap(server, A, 2);
            pair(&mut app, A, 2);

            // A non-modal child shares the root's visibility but can have
            // its own keyboard resource. Select the uncovered parent first.
            let child = app.client.show_dialog(None, false, (80, 80), BLUE).unwrap();
            app.expect(Event::Frame(child));
            click(server, 360., 4);
            reset(&mut app);
            assert_eq!(app.client.keyboard_focus(), Some(Surface::Toplevel));
            let colors = || {
                server.call(|s| {
                    [
                        pixel(s, 0, 100, 120),
                        pixel(s, 0, 540, 120),
                        pixel(s, 0, 480, 240),
                    ]
                })
            };
            assert_eq!(colors(), [RED, GREEN, BLUE]);
            request(&mut app);
            app.expect(Event::KeyboardFocus(false));
            peer.expect(Event::KeyboardFocus(true));
            tap(server, A, 7);
            pair(&mut peer, A, 7);
            let single = colors();
            assert_eq!(single[0], RED);
            assert!(!single.contains(&GREEN));
            assert!(!single.contains(&BLUE));
            request(&mut peer);
            peer.expect(Event::KeyboardFocus(false));
            peer.take("minimized peer", |e| matches!(e, Event::LeftOutput(_)));
            let empty = colors();
            assert!(!empty.contains(&RED));
            assert!(!empty.contains(&GREEN));
            assert!(!empty.contains(&BLUE));

            restore(server, &mut peer, 9);
            assert_eq!(colors(), single);
            keys(&mut app, &[]);
            assert_eq!(app.client.keyboard_focus(), None);
            restore(server, &mut app, 20);
            peer.expect(Event::KeyboardFocus(false));
            assert_eq!(peer.client.keyboard_focus(), None);
            assert_eq!(colors(), [RED, GREEN, BLUE]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn a_grab_protects_both_the_owner_and_the_minimized_neighbor() {
    desktop(
        "keyboard::actions::minimize::a_grab_protects_both_the_owner_and_the_minimized_neighbor",
        |runtime, server| {
            let mut peer = window(runtime, server, 0, "Peer", RED);
            let mut app = editor(runtime, server, GREEN);
            peer.expect(Event::KeyboardFocus(false));
            reset(&mut peer);
            server.input(Key(SUPER, true, 1));
            server.refresh(|s| s.input(Key(H, true, 2)));
            app.expect(Event::KeyboardFocus(false));
            peer.expect(Event::KeyboardFocus(true));
            peer.expect(Event::EnterKey(SUPER));
            server.input(Key(H, true, 3));
            server.input(Key(SUPER, false, 4));
            server.input(Key(H, false, 5));
            keys(&mut app, &[(SUPER, true, 1)]);
            keys(&mut peer, &[(SUPER, false, 4)]);
            assert!(!peer.pending.contains(&Event::EnterKey(H)));

            server.input(Motion(100., 240., 6));
            server.input(Button(BTN_LEFT, true, 7));
            peer.left_button(true, 7);
            request(&mut peer);
            server.input(Key(SUPER, true, 8));
            tap(server, H, 9);
            server.input(Key(SHIFT, true, 11));
            server.input(Key(H, true, 12));
            server.input(Button(BTN_LEFT, false, 13));
            peer.left_button(false, 13);
            server.input(Key(H, false, 14));
            server.input(Key(SHIFT, false, 15));
            server.input(Key(SUPER, false, 16));
            peer.client.request_frame().unwrap();
            peer.expect(Event::Frame(0));
            keys(
                &mut peer,
                &[
                    (SUPER, true, 8),
                    (SHIFT, true, 11),
                    (SHIFT, false, 15),
                    (SUPER, false, 16),
                ],
            );
            keys(&mut app, &[]);
            assert_eq!(peer.client.keyboard_focus(), Some(Surface::Toplevel));
            assert_eq!(app.client.keyboard_focus(), None);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 100, 120), RED);
                assert_ne!(pixel(s, 0, 540, 120), GREEN);
            });
            restore(server, &mut app, 17);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn a_profile_without_restore_cannot_strand_an_xdg_client() {
    desktop(
        "keyboard::actions::minimize::a_profile_without_restore_cannot_strand_an_xdg_client",
        |runtime, server| {
            install(
                server,
                Profile {
                    bindings: Some(Vec::new()),
                    ..Profile::default()
                },
            );
            let mut app = editor(runtime, server, GREEN);
            request(&mut app);
            app.client.request_frame().unwrap();
            app.expect(Event::Frame(0));
            server.call(|s| assert_eq!(pixel(s, 0, 100, 120), GREEN));
            tap(server, A, 1);
            pair(&mut app, A, 1);
            assert_eq!(app.client.keyboard_focus(), Some(Surface::Toplevel));
        },
    );
}
