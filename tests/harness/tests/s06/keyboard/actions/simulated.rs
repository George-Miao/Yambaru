use super::expansion::View::{Fullscreen, Maximized, Normal, Simulated};
use super::expansion::{F, M, View, accept, steady, toggle};
use super::{
    A, BLUE, Client, Event, GREEN, Key, RED, SHIFT, SUPER, Server, Surface, click, desktop, editor,
    keys, pair, pixel, reset, tap, text, window,
};

fn simulate(server: &Server, app: &mut Client, time: u32, view: View) {
    server.input(Key(SUPER, true, time));
    server.input(Key(SHIFT, true, time + 1));
    server.input(Key(F, true, time + 2));
    accept(app, view);
    // Repeat after the frame, then drop Shift before releasing F. Neither
    // edge may toggle again or leak a real fullscreen shortcut.
    server.input(Key(F, true, time + 3));
    server.input(Key(SHIFT, false, time + 4));
    server.input(Key(F, false, time + 5));
    server.input(Key(SUPER, false, time + 6));
    keys(
        app,
        &[
            (SUPER, true, time),
            (SHIFT, true, time + 1),
            (SHIFT, false, time + 4),
            (SUPER, false, time + 6),
        ],
    );
    steady(app, Surface::Toplevel);
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn fullscreen_requests_stay_in_the_tile_until_the_user_expands_it() {
    desktop(
        "keyboard::actions::simulated::fullscreen_requests_stay_in_the_tile_until_the_user_expands_it",
        |runtime, server| {
            let mut peer = window(runtime, server, 0, "Peer", RED);
            let mut app = editor(runtime, server, GREEN);
            peer.expect(Event::KeyboardFocus(false));
            reset(&mut peer);
            reset(&mut app);
            let colors = || server.call(|s| [100, 540].map(|x| pixel(s, 0, x, 120)));
            assert_eq!(colors(), [RED, GREEN]);
            simulate(server, &mut app, 1, Simulated(320, 480));
            assert_eq!(colors(), [RED, BLUE]);

            // Each refusal needs its own serial, even with unchanged flags and size.
            for _ in 0..2 {
                app.client.shell().1.set_fullscreen(None);
                app.sync();
                accept(&mut app, Simulated(320, 480));
                steady(&app, Surface::Toplevel);
                assert_eq!(colors(), [RED, BLUE]);
            }
            app.client.maximize(true).unwrap();
            accept(&mut app, Simulated(320, 480));
            assert_eq!(colors(), [RED, BLUE]);
            tap(server, A, 8);
            pair(&mut app, A, 8);
            text(&app, A, "a");
            steady(&app, Surface::Toplevel);
            keys(&mut peer, &[]);
            app.client.fullscreen(None).unwrap();
            accept(&mut app, Normal(320, 480));
            assert_eq!(colors(), [RED, GREEN]);

            simulate(server, &mut app, 10, Simulated(320, 480));
            toggle(server, &mut app, F, 17, Fullscreen);
            assert_eq!(colors(), [BLUE, BLUE]);
            // One resize with fullscreen still set, not an unset/set pair.
            simulate(server, &mut app, 22, Simulated(320, 480));
            assert_eq!(colors(), [RED, BLUE]);
            toggle(server, &mut app, M, 29, Maximized);
            assert_eq!(colors(), [GREEN, GREEN]);
            simulate(server, &mut app, 34, Simulated(320, 480));
            assert_eq!(colors(), [RED, BLUE]);
            simulate(server, &mut app, 41, Normal(320, 480));
            assert_eq!(colors(), [RED, GREEN]);

            simulate(server, &mut app, 48, Simulated(320, 480));
            click(server, 100., 55);
            peer.expect(Event::KeyboardFocus(true));
            app.expect(Event::KeyboardFocus(false));
            tap(server, A, 58);
            pair(&mut peer, A, 58);
            text(&peer, A, "a");
            keys(&mut app, &[]);
            assert!(app.client.fullscreen_configured());
            assert_eq!(colors(), [RED, BLUE]);
        },
    );
}
