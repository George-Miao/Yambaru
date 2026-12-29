use super::expansion::View::Normal;
use super::expansion::{accept, steady};
use super::grouping::{LEFT_BRACE, columns};
use super::sizing::R;
use super::{
    A, BLUE, Client, Event, GREEN, Key, Path, RED, SHIFT, SPACE, SUPER, Server, Surface, desktop,
    keys, pair, pixel, reset, resize, resize_pair, resize_tiles, tap,
};

const TAB: u32 = 15;
const W: u32 = 17;
const CTRL: u32 = 29;
const V: u32 = 47;
const UP: u32 = 103;
const LEFT: u32 = 105;
const RIGHT: u32 = 106;
const DOWN: u32 = 108;

fn bands(runtime: &Path, server: &Server) -> (Client, Client) {
    let (mut top, mut bottom) = columns(runtime, server);
    server.input(Key(SUPER, true, 2));
    server.input(Key(V, true, 3));
    resize_tiles(640, [(&mut top, RED, 240), (&mut bottom, GREEN, 240)]);
    // A repeated down after presentation must not undo the switch.
    server.input(Key(V, true, 4));
    server.input(Key(V, false, 5));
    keys(&mut bottom, &[(SUPER, true, 2)]);
    steady(&bottom, Surface::Toplevel);
    server.call(|s| {
        for x in [0, 639] {
            assert_eq!(pixel(s, 0, x, 0), RED);
            assert_eq!(pixel(s, 0, x, 239), RED);
            assert_eq!(pixel(s, 0, x, 240), GREEN);
            assert_eq!(pixel(s, 0, x, 479), GREEN);
        }
    });
    (top, bottom)
}

fn transfer(from: &mut Client, to: &mut Client) {
    from.expect(Event::KeyboardFocus(false));
    to.expect(Event::KeyboardFocus(true));
    to.expect(Event::EnterKey(SUPER));
    assert_eq!(from.client.keyboard_focus(), None);
    assert_eq!(to.client.keyboard_focus(), Some(Surface::Toplevel));
}

fn split(server: &Server, left: &mut Client, right: &mut Client, width: i32, height: i32) {
    resize([
        (left, RED, width, height),
        (right, GREEN, 640 - width, height),
    ]);
    server.call(move |s| {
        let x = width as usize;
        let y = height as usize;
        for row in [0, y - 1] {
            assert_eq!(pixel(s, 0, 0, row), RED);
            assert_eq!(pixel(s, 0, x - 1, row), RED);
            assert_eq!(pixel(s, 0, x, row), GREEN);
            assert_eq!(pixel(s, 0, 639, row), GREEN);
        }
        if y < 480 {
            for edge in [x - 1, x] {
                assert!(![RED, GREEN].contains(&pixel(s, 0, edge, y)));
            }
        }
    });
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn strips_restore_independent_groups_and_presets() {
    desktop(
        "keyboard::actions::vertical::strips_restore_independent_groups_and_presets",
        |runtime, server| {
            let (mut left, mut right) = bands(runtime, server);
            tap(server, UP, 6);
            transfer(&mut right, &mut left);
            tap(server, DOWN, 8);
            transfer(&mut left, &mut right);
            tap(server, LEFT_BRACE, 10);
            split(server, &mut left, &mut right, 320, 240);
            tap(server, R, 12);
            split(server, &mut left, &mut right, 320, 320);
            for (time, height) in [(14, 480), (16, 320)] {
                tap(server, W, time);
                split(server, &mut left, &mut right, 320, height);
            }
            server.input(Key(SHIFT, true, 18));
            tap(server, R, 19);
            server.input(Key(SHIFT, false, 21));
            split(server, &mut left, &mut right, 214, 320);

            // Both horizontal columns still have their original widths.
            tap(server, V, 22);
            resize_pair([(&mut left, RED, 480), (&mut right, GREEN, 480)]);
            for (time, width) in [(24, 426), (26, 213)] {
                tap(server, R, time);
                accept(&mut right, Normal(width, 480));
            }
            let columns = || {
                server.call(|s| {
                    for y in [0, 479] {
                        assert_eq!(pixel(s, 0, 319, y), RED);
                        assert_eq!(pixel(s, 0, 320, y), GREEN);
                        assert_eq!(pixel(s, 0, 532, y), GREEN);
                        assert_ne!(pixel(s, 0, 533, y), GREEN);
                    }
                });
            };
            columns();
            tap(server, V, 28);
            split(server, &mut left, &mut right, 214, 320);
            server.input(Key(CTRL, true, 30));
            tap(server, R, 31);
            server.input(Key(CTRL, false, 33));
            split(server, &mut left, &mut right, 320, 320);
            tap(server, SPACE, 34);
            resize([(&mut left, RED, 320, 480), (&mut right, GREEN, 213, 480)]);
            columns();
            server.input(Key(SUPER, false, 36));
            keys(
                &mut right,
                &[
                    (SHIFT, true, 18),
                    (SHIFT, false, 21),
                    (CTRL, true, 30),
                    (CTRL, false, 33),
                    (SUPER, false, 36),
                ],
            );
            tap(server, A, 37);
            pair(&mut right, A, 37);
            keys(&mut left, &[]);
        },
    );
}

fn shown(server: &Server, app: &mut Client, color: [u8; 3]) {
    app.sync();
    resize([(app, color, 640, 240)]);
    server.call(move |s| {
        for x in [0, 319, 320, 639] {
            assert_eq!(pixel(s, 0, x, 0), color);
            assert_eq!(pixel(s, 0, x, 239), color);
            assert!(![RED, GREEN, BLUE].contains(&pixel(s, 0, x, 240)));
        }
    });
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn left_and_right_wrap_across_three_tabs_in_one_band() {
    desktop(
        "keyboard::actions::vertical::left_and_right_wrap_across_three_tabs_in_one_band",
        |runtime, server| {
            let (mut first, mut middle) = bands(runtime, server);
            tap(server, LEFT_BRACE, 6);
            split(server, &mut first, &mut middle, 320, 240);
            server.input(Key(SUPER, false, 8));
            keys(&mut middle, &[(SUPER, false, 8)]);

            // A new client opens below the split. Three tabs distinguish
            // wrapping from stepping in the wrong direction.
            server.call(|s| s.workspace_open_on(0).unwrap());
            let mut last = Client::configured(runtime, "Last", 640, 240);
            assert!(last.client.ack_configure());
            let frame = last.client.commit_acked(640, 240, BLUE).unwrap();
            last.expect(Event::Frame(frame));
            last.output();
            last.expect(Event::KeyboardFocus(true));
            middle.expect(Event::KeyboardFocus(false));
            reset(&mut last);
            server.input(Key(SUPER, true, 9));
            tap(server, LEFT_BRACE, 10);
            resize([
                (&mut first, RED, 214, 240),
                (&mut middle, GREEN, 213, 240),
                (&mut last, BLUE, 213, 240),
            ]);
            tap(server, TAB, 12);
            shown(server, &mut last, BLUE);
            for app in [&mut first, &mut middle] {
                app.take("hidden tab", |e| matches!(e, Event::LeftOutput(_)));
            }
            tap(server, RIGHT, 14);
            shown(server, &mut first, RED);
            first.output();
            transfer(&mut last, &mut first);
            server.input(Key(SUPER, false, 16));
            keys(&mut first, &[(SUPER, false, 16)]);
            keys(&mut last, &[(SUPER, true, 9)]);
            tap(server, A, 17);
            pair(&mut first, A, 17);

            server.input(Key(SUPER, true, 19));
            tap(server, LEFT, 20);
            shown(server, &mut last, BLUE);
            last.output();
            transfer(&mut first, &mut last);
            server.input(Key(SUPER, false, 22));
            keys(&mut last, &[(SUPER, false, 22)]);
            keys(&mut first, &[(SUPER, true, 19)]);
            tap(server, A, 23);
            pair(&mut last, A, 23);
            keys(&mut first, &[]);
            keys(&mut middle, &[]);
        },
    );
}
