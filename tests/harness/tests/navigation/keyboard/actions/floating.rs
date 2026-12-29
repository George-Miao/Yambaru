use super::expansion::View::{Maximized, Normal};
use super::expansion::{accept, steady};
use super::{
    A, BTN_LEFT, Button, Client, Event, GREEN, Key, Motion, RED, SHIFT, SPACE, SUPER, Server,
    Surface, desktop, editor, keys, pair, pixel, reset, tap, window,
};

const BTN_RIGHT: u32 = 0x111;

fn chord(server: &Server, app: &mut Client, time: u32, size: Option<(i32, i32)>) {
    server.input(Key(SUPER, true, time));
    server.input(Key(SHIFT, true, time + 1));
    server.input(Key(SPACE, true, time + 2));
    if let Some((width, height)) = size {
        accept(app, Normal(width, height));
        // A second down after presentation must not reverse the first one.
        server.input(Key(SPACE, true, time + 3));
    }
    server.input(Key(SHIFT, false, time + 4));
    server.input(Key(SUPER, false, time + 5));
    server.input(Key(SPACE, false, time + 6));
    keys(
        app,
        &[
            (SUPER, true, time),
            (SHIFT, true, time + 1),
            (SHIFT, false, time + 4),
            (SUPER, false, time + 5),
        ],
    );
    steady(app, Surface::Toplevel);
}

fn bounds(server: &Server, left: usize, top: usize, right: usize, bottom: usize) {
    server.call(move |s| {
        let x = (left + right) / 2;
        let y = (top + bottom) / 2;
        for (inside, outside) in [
            ((left, y), (left - 1, y)),
            ((right - 1, y), (right, y)),
            ((x, top), (x, top - 1)),
            ((x, bottom - 1), (x, bottom)),
        ] {
            assert_eq!(pixel(s, 0, inside.0, inside.1), GREEN, "inside {inside:?}");
            assert_ne!(
                pixel(s, 0, outside.0, outside.1),
                GREEN,
                "outside {outside:?}"
            );
        }
    });
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn keyboard_owner_floats_once_then_returns_to_its_column() {
    desktop(
        "keyboard::actions::floating::keyboard_owner_floats_once_then_returns_to_its_column",
        |runtime, server| {
            let mut peer = window(runtime, server, 0, "Peer", RED);
            let mut app = editor(runtime, server, GREEN);
            peer.expect(Event::KeyboardFocus(false));
            reset(&mut peer);
            reset(&mut app);
            server.input(Motion(800., 240., 1));
            server.input(Motion(100., 240., 2));
            peer.expect(Event::PointerFocus(Some(Surface::Toplevel)));
            let columns = || server.call(|s| [pixel(s, 0, 319, 240), pixel(s, 0, 320, 240)]);
            assert_eq!(columns(), [RED, GREEN]);

            server.input(Key(SHIFT, true, 3));
            tap(server, SPACE, 4);
            server.input(Key(SHIFT, false, 6));
            keys(
                &mut app,
                &[
                    (SHIFT, true, 3),
                    (SPACE, true, 4),
                    (SPACE, false, 5),
                    (SHIFT, false, 6),
                ],
            );
            steady(&app, Surface::Toplevel);
            chord(server, &mut app, 7, Some((320, 360)));
            bounds(server, 160, 60, 480, 420);
            chord(server, &mut app, 14, Some((320, 480)));
            assert_eq!(columns(), [RED, GREEN]);
            tap(server, A, 21);
            pair(&mut app, A, 21);
            keys(&mut peer, &[]);
            assert!(
                !peer
                    .pending
                    .iter()
                    .any(|e| matches!(e, Event::KeyboardFocus(_) | Event::EnterKey(_)))
            );
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn refloating_restores_the_resized_corner() {
    desktop(
        "keyboard::actions::floating::refloating_restores_the_resized_corner",
        |runtime, server| {
            let mut app = editor(runtime, server, GREEN);
            reset(&mut app);
            chord(server, &mut app, 1, Some((320, 360)));
            // Pull the upper left corner inward so both origin and size change.
            server.refresh(|s| {
                s.input(Motion(166., 66., 8));
                s.input(Key(SUPER, true, 9));
                s.input(Button(BTN_RIGHT, true, 10));
            });
            server.input(Key(SUPER, false, 11));
            server.refresh(|s| s.input(Motion(206., 126., 12)));
            server.refresh(|s| s.input(Button(BTN_RIGHT, false, 13)));
            accept(&mut app, Normal(280, 300));
            bounds(server, 200, 120, 480, 420);
            reset(&mut app);
            chord(server, &mut app, 14, Some((320, 480)));
            chord(server, &mut app, 21, Some((280, 300)));
            bounds(server, 200, 120, 480, 420);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn maximize_and_pointer_grab_protect_the_tile() {
    desktop(
        "keyboard::actions::floating::maximize_and_pointer_grab_protect_the_tile",
        |runtime, server| {
            let mut app = editor(runtime, server, GREEN);
            reset(&mut app);
            app.client.maximize(true).unwrap();
            accept(&mut app, Maximized);
            chord(server, &mut app, 1, None);
            assert!(app.client.maximized());
            server.call(|s| assert_eq!(pixel(s, 0, 540, 240), GREEN));
            app.client.maximize(false).unwrap();
            accept(&mut app, Normal(320, 480));

            server.input(Motion(80., 240., 8));
            server.input(Button(BTN_LEFT, true, 9));
            app.left_button(true, 9);
            chord(server, &mut app, 10, None);
            server.input(Button(BTN_LEFT, false, 17));
            app.left_button(false, 17);
            server.call(|s| assert_eq!(pixel(s, 0, 80, 240), GREEN));
            chord(server, &mut app, 18, Some((320, 360)));
            bounds(server, 160, 60, 480, 420);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn focus_switches_layers_without_retiling_either_client() {
    use super::{Action, Binding, Match, Modifiers, Profile, Trigger, install};

    desktop(
        "keyboard::actions::floating::focus_switches_layers_without_retiling_either_client",
        |runtime, server| {
            let mut profile = Profile::desktop();
            profile.bindings.as_mut().unwrap().push(Binding {
                key: Match::Code(47),
                modifiers: Modifiers {
                    logo: true,
                    shift: true,
                    ..Modifiers::default()
                },
                action: Action::SwitchFocusLayer,
                trigger: Trigger::Press,
                cooldown_ms: 0,
                label: None,
            });
            install(server, profile);
            let (mut tile, mut floating) = super::grouping::columns(runtime, server);
            chord(server, &mut floating, 3, Some((320, 360)));
            bounds(server, 160, 60, 480, 420);
            let switch = |time| {
                server.input(Key(SUPER, true, time));
                server.input(Key(SHIFT, true, time + 1));
                tap(server, 47, time + 2);
                server.input(Key(SHIFT, false, time + 4));
                server.input(Key(SUPER, false, time + 5));
            };
            switch(10);
            tile.expect(Event::KeyboardFocus(true));
            floating.expect(Event::KeyboardFocus(false));
            reset(&mut tile);
            tap(server, A, 16);
            pair(&mut tile, A, 16);
            switch(18);
            floating.expect(Event::KeyboardFocus(true));
            tile.expect(Event::KeyboardFocus(false));
            reset(&mut floating);
            tap(server, A, 24);
            pair(&mut floating, A, 24);
            bounds(server, 160, 60, 480, 420);
        },
    );
}
