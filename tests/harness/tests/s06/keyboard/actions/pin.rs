use super::expansion::View::{Fullscreen, Normal};
use super::expansion::{F, accept, steady, toggle};
use super::{
    A, BLUE, Event, GREEN, Key, RED, SHIFT, SUPER, Surface, click, desktop, editor, pair, pixel,
    reset, tap, window,
};

const T: u32 = 20;
const H: u32 = 35;

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn pinned_tile_refuses_fullscreen_then_returns_to_its_column() {
    desktop(
        "keyboard::actions::pin::pinned_tile_refuses_fullscreen_then_returns_to_its_column",
        |runtime, server| {
            let mut peer = window(runtime, server, 0, "Peer", RED);
            let mut app = editor(runtime, server, GREEN);
            peer.expect(Event::KeyboardFocus(false));
            reset(&mut app);
            let colors =
                || server.call(|s| [159, 160, 319, 320, 479, 480].map(|x| pixel(s, 0, x, 240)));
            let columns = colors();
            assert_eq!(columns, [RED, RED, RED, GREEN, GREEN, GREEN]);
            toggle(server, &mut app, T, 1, Normal(320, 360));
            let pinned = colors();
            assert_eq!(pinned[..5], [RED, GREEN, GREEN, GREEN, GREEN]);
            assert_ne!(pinned[5], GREEN);

            app.client.shell().1.set_fullscreen(None);
            app.sync();
            accept(&mut app, Normal(320, 360));
            steady(&app, Surface::Toplevel);
            assert_eq!(colors(), pinned);
            toggle(server, &mut app, T, 6, Normal(320, 480));
            assert_eq!(colors(), columns);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn pin_takes_clicks_above_fullscreen_and_survives_minimize() {
    desktop(
        "keyboard::actions::pin::pin_takes_clicks_above_fullscreen_and_survives_minimize",
        |runtime, server| {
            let mut peer = window(runtime, server, 0, "Peer", RED);
            let mut app = editor(runtime, server, GREEN);
            peer.expect(Event::KeyboardFocus(false));
            reset(&mut app);
            toggle(server, &mut app, T, 1, Normal(320, 360));
            click(server, 100., 6);
            peer.expect(Event::KeyboardFocus(true));
            app.expect(Event::KeyboardFocus(false));
            reset(&mut peer);
            toggle(server, &mut peer, F, 9, Fullscreen);
            let colors = || server.call(|s| [59, 60, 419, 420].map(|y| pixel(s, 0, 240, y)));
            assert_eq!(colors(), [BLUE, GREEN, GREEN, BLUE]);

            click(server, 240., 14);
            app.expect(Event::KeyboardFocus(true));
            peer.expect(Event::KeyboardFocus(false));
            tap(server, A, 17);
            pair(&mut app, A, 17);
            assert!(peer.client.fullscreen_configured());
            assert_eq!(colors(), [BLUE, GREEN, GREEN, BLUE]);

            app.client.shell().1.set_minimized();
            app.sync();
            app.expect(Event::KeyboardFocus(false));
            peer.expect(Event::KeyboardFocus(true));
            assert_eq!(colors(), [BLUE; 4]);
            server.input(Key(SUPER, true, 19));
            server.input(Key(SHIFT, true, 20));
            tap(server, H, 21);
            server.input(Key(SHIFT, false, 23));
            server.input(Key(SUPER, false, 24));
            app.expect(Event::KeyboardFocus(true));
            peer.expect(Event::KeyboardFocus(false));
            assert!(peer.client.fullscreen_configured());
            assert_eq!(colors(), [BLUE, GREEN, GREEN, BLUE]);

            // Unpinning behind an expansion must return the keyboard to
            // the resident, otherwise the user cannot leave fullscreen.
            server.input(Key(SUPER, true, 25));
            tap(server, T, 26);
            server.input(Key(SUPER, false, 28));
            app.expect(Event::KeyboardFocus(false));
            peer.expect(Event::KeyboardFocus(true));
            assert_eq!(colors(), [BLUE; 4]);
            reset(&mut peer);
            toggle(server, &mut peer, F, 29, Normal(320, 480));
            accept(&mut app, Normal(320, 480));
            assert_eq!(colors(), [GREEN; 4]);
            assert_eq!(server.call(|s| pixel(s, 0, 540, 120)), GREEN);
        },
    );
}
