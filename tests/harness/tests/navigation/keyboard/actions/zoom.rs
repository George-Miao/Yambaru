use yambaru::TestInput::Relative;
use yambaru_wayland::keyboard::Profile;

use super::{
    BTN_LEFT, Button, Event, GREEN, Motion, RED, change, desktop, keys, pair, pixel, tap, window,
};
use crate::keyboard::{RESET_ZOOM, ZOOM_IN, ZOOM_OUT, magnify};

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn bounded_steps_follow_the_mouse_without_warping_clicks() {
    desktop(
        "keyboard::actions::zoom::bounded_steps_follow_the_mouse_without_warping_clicks",
        |runtime, server| {
            let mut left = window(runtime, server, 0, "Left", RED);
            let mut right = window(runtime, server, 0, "Right", GREEN);
            right.expect(Event::KeyboardFocus(true));
            let edge = |x: usize| {
                server.call(move |s| {
                    assert_eq!(pixel(s, 0, x - 1, 100), RED);
                    assert_eq!(pixel(s, 0, x, 100), GREEN);
                });
            };
            server.input(Motion(352.5, 216., 1));
            for (time, key) in [(2, ZOOM_IN), (4, ZOOM_OUT), (6, RESET_ZOOM)] {
                tap(server, key, time);
                pair(&mut right, key, time);
            }
            edge(320);

            // The half pixel matters: round the pan, not the mouse position.
            magnify(server, 8);
            edge(287);
            change(server, ZOOM_IN, 10);
            edge(222);
            change(server, ZOOM_IN, 12);
            edge(92);
            tap(server, ZOOM_IN, 14);
            right.client.request_frame().unwrap();
            right.expect(Event::Frame(0));
            edge(92);

            // The old 8x view shows green here. The new one must show red,
            // including under the enlarged software cursor's horizontal arm.
            server.refresh(|s| s.input(Relative(-64., 4., 16_000)));
            left.expect(Event::PointerEnter { x: 288.5, y: 220. });
            edge(540);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 320, 220), [255; 3]);
                assert_eq!(pixel(s, 0, 352, 220), RED);
            });
            server.input(Button(BTN_LEFT, true, 17));
            server.input(Button(BTN_LEFT, false, 18));
            left.left_button(true, 17);
            left.left_button(false, 18);
            right.expect(Event::KeyboardFocus(false));

            change(server, ZOOM_OUT, 19);
            edge(414);
            change(server, RESET_ZOOM, 21);
            edge(320);
            tap(server, ZOOM_OUT, 23);
            server.refresh(|s| s.input(Relative(2., -1., 25_000)));
            left.expect(Event::Motion { x: 290.5, y: 219. });
            edge(320);

            change(server, ZOOM_IN, 27);
            edge(349);
            let defaults = Profile::desktop().prepare().unwrap();
            server.refresh(move |s| s.install_keyboard(defaults));
            edge(320);
            tap(server, ZOOM_IN, 29);
            pair(&mut left, ZOOM_IN, 29);
            for app in [&mut left, &mut right] {
                keys(app, &[]);
                assert!(
                    !app.pending
                        .iter()
                        .any(|e| matches!(e, Event::Button { .. }))
                );
            }
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn fractional_hotspot_keeps_the_last_hit_texel_before_the_tile_edge() {
    desktop(
        "keyboard::actions::zoom::fractional_hotspot_keeps_the_last_hit_texel_before_the_tile_edge",
        |runtime, server| {
            let mut left = window(runtime, server, 0, "Left", RED);
            let mut right = window(runtime, server, 0, "Right", GREEN);
            right.expect(Event::KeyboardFocus(true));
            server.input(Motion(480., 240., 0));
            server.input(Motion(319.75, 240., 1));
            left.expect(Event::PointerEnter { x: 319.75, y: 240. });
            magnify(server, 2);
            change(server, ZOOM_IN, 4);
            change(server, ZOOM_IN, 6);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 305, 256), RED);
                assert_eq!(pixel(s, 0, 306, 256), [255; 3]);
                assert_eq!(pixel(s, 0, 329, 256), [255; 3]);
                assert_eq!(pixel(s, 0, 330, 256), GREEN);
            });
            server.input(Button(BTN_LEFT, true, 8));
            server.input(Button(BTN_LEFT, false, 9));
            left.left_button(true, 8);
            left.left_button(false, 9);
            right.expect(Event::KeyboardFocus(false));
        },
    );
}
