use yambaru_core::Subscription;
use yambaru_core::layout::Mode;

use super::expansion::View::Normal;
use super::expansion::{accept, steady};
use super::{
    A, BLUE, BTN_LEFT, Button, Event, GREEN, Key, Motion, RED, SPACE, SUPER, Surface, desktop,
    editor, head, keys, pair, pixel, reset, resize_pair, tap, window,
};

const G: u32 = 34;

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn grid_selects_the_lower_tile_then_space_restores_master() {
    desktop(
        "keyboard::actions::grid::grid_selects_the_lower_tile_then_space_restores_master",
        |runtime, server| {
            let mut first = window(runtime, server, 0, "First", RED);
            let mut second = window(runtime, server, 0, "Second", GREEN);
            let mut third = window(runtime, server, 0, "Third", BLUE);
            third.expect(Event::KeyboardFocus(true));
            // Desktop clients open on the keyboard head. Put a passive
            // copy under the pointer and leave that workspace in scroll.
            server.refresh(|s| {
                let owner = s.workspace_keyboard().unwrap().1.unwrap();
                let (_, other) = head(s, 1);
                s.workspace_subscribe(other, "shared", Subscription::Saved)
                    .unwrap();
                s.workspace_share(owner.placement.window, "shared").unwrap();
            });
            third.output();
            for app in [&mut first, &mut second, &mut third] {
                reset(app);
            }
            server.input(Motion(800., 240., 1));
            let colors = || {
                server.call(|s| {
                    let (dock, other) = head(s, 1);
                    assert_eq!(
                        s.displayed_workspace(dock),
                        Some((other, Mode::Scroll, false))
                    );
                    // The cursor is at physical (240, 360) on this 1.5x head.
                    assert_eq!(pixel(s, 1, 320, 360), BLUE);
                    [(100, 120), (100, 360), (400, 120), (400, 360)].map(|(x, y)| pixel(s, 0, x, y))
                })
            };
            server.input(Key(SUPER, true, 2));
            tap(server, SPACE, 3);
            resize_pair([(&mut second, GREEN, 240), (&mut third, BLUE, 240)]);
            let master = colors();
            assert_eq!(master, [RED, RED, GREEN, BLUE]);

            server.input(Key(G, true, 5));
            resize_pair([(&mut first, RED, 240), (&mut third, BLUE, 480)]);
            server.input(Key(SUPER, false, 6));
            server.input(Key(G, false, 7));
            keys(&mut third, &[(SUPER, true, 2), (SUPER, false, 6)]);
            assert_eq!(colors(), [RED, GREEN, BLUE, BLUE]);
            assert!(!third.pending.contains(&Event::PreferredScale(180)));

            server.input(Motion(160., 360., 8));
            second.expect(Event::PointerEnter { x: 160., y: 120. });
            server.input(Button(BTN_LEFT, true, 9));
            server.input(Button(BTN_LEFT, false, 10));
            second.left_button(true, 9);
            second.left_button(false, 10);
            third.expect(Event::KeyboardFocus(false));
            second.expect(Event::KeyboardFocus(true));
            tap(server, A, 11);
            pair(&mut second, A, 11);

            server.input(Key(SUPER, true, 13));
            tap(server, SPACE, 14);
            resize_pair([(&mut first, RED, 480), (&mut third, BLUE, 240)]);
            server.input(Key(SUPER, false, 16));
            keys(&mut second, &[(SUPER, true, 13), (SUPER, false, 16)]);
            assert_eq!(colors(), master);
            keys(&mut third, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn grab_blocks_grid_until_a_fresh_press() {
    desktop(
        "keyboard::actions::grid::grab_blocks_grid_until_a_fresh_press",
        |runtime, server| {
            let mut app = editor(runtime, server, GREEN);
            reset(&mut app);
            server.input(Motion(100., 120., 1));
            server.input(Button(BTN_LEFT, true, 2));
            app.left_button(true, 2);
            server.input(Key(SUPER, true, 3));
            server.input(Key(G, true, 4));
            server.input(Button(BTN_LEFT, false, 5));
            app.left_button(false, 5);
            server.input(Key(G, false, 6));
            app.client.request_frame().unwrap();
            app.expect(Event::Frame(0));
            keys(&mut app, &[(SUPER, true, 3)]);
            steady(&app, Surface::Toplevel);
            let far_edge = || server.call(|s| pixel(s, 0, 540, 120));
            assert_ne!(far_edge(), GREEN);

            server.input(Key(G, true, 7));
            accept(&mut app, Normal(640, 480));
            // A repeated down after presentation must not undo the toggle.
            server.input(Key(G, true, 8));
            server.input(Key(G, false, 9));
            keys(&mut app, &[]);
            steady(&app, Surface::Toplevel);
            assert_eq!(far_edge(), GREEN);
            tap(server, G, 10);
            accept(&mut app, Normal(320, 480));
            server.input(Key(SUPER, false, 12));
            keys(&mut app, &[(SUPER, false, 12)]);
            steady(&app, Surface::Toplevel);
            assert_ne!(far_edge(), GREEN);
        },
    );
}
