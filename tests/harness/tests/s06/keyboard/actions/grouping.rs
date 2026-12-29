use super::expansion::steady;
use super::{
    A, Client, Event, GREEN, Key, Motion, PAGE_DOWN, PAGE_UP, Path, RED, SPACE, SUPER, Server,
    Surface, desktop, keys, pair, pixel, reset, resize_pair, tap, window,
};

pub(super) const LEFT_BRACE: u32 = 26;
const RIGHT_BRACE: u32 = 27;

pub(super) fn columns(runtime: &Path, server: &Server) -> (Client, Client) {
    let mut left = window(runtime, server, 0, "Left", RED);
    let mut right = window(runtime, server, 0, "Right", GREEN);
    right.expect(Event::KeyboardFocus(true));
    reset(&mut left);
    reset(&mut right);
    server.input(Motion(800., 240., 1));
    (left, right)
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn group_survives_layout_and_workspace_switches() {
    desktop(
        "keyboard::actions::grouping::group_survives_layout_and_workspace_switches",
        |runtime, server| {
            let (mut left, mut right) = columns(runtime, server);
            let colors = || {
                server.call(|s| {
                    let edges = [(319, 239), (319, 240), (320, 239), (320, 240)];
                    edges.map(|(x, y)| pixel(s, 0, x, y))
                })
            };
            let columns = [RED, RED, GREEN, GREEN];
            assert_eq!(colors(), columns);

            // Neither tile has a sibling yet. The binding still owns both
            // edges.
            server.input(Key(SUPER, true, 2));
            tap(server, RIGHT_BRACE, 3);
            keys(&mut right, &[(SUPER, true, 2)]);
            steady(&right, Surface::Toplevel);
            assert_eq!(colors(), columns);

            tap(server, LEFT_BRACE, 5);
            resize_pair([(&mut left, RED, 240), (&mut right, GREEN, 240)]);
            let grouped = colors();
            let [top, bottom, beyond_top, beyond_bottom] = grouped;
            assert_eq!([top, bottom], [RED, GREEN]);
            for color in [beyond_top, beyond_bottom] {
                assert!(![RED, GREEN].contains(&color));
            }
            server.input(Key(SUPER, false, 7));
            keys(&mut right, &[(SUPER, false, 7)]);
            steady(&right, Surface::Toplevel);
            tap(server, A, 8);
            pair(&mut right, A, 8);
            keys(&mut left, &[]);

            // Returning from master to scroll must restore both rows.
            server.input(Key(SUPER, true, 10));
            for (time, height, expected) in [(11, 480, columns), (13, 240, grouped)] {
                tap(server, SPACE, time);
                resize_pair([(&mut left, RED, height), (&mut right, GREEN, height)]);
                assert_eq!(colors(), expected);
            }
            tap(server, PAGE_DOWN, 15);
            right.expect(Event::KeyboardFocus(false));
            for app in [&mut left, &mut right] {
                app.take("left workspace", |e| matches!(e, Event::LeftOutput(_)));
            }
            keys(&mut right, &[(SUPER, true, 10)]);
            tap(server, PAGE_UP, 17);
            left.output();
            right.output();
            right.expect(Event::KeyboardFocus(true));
            right.expect(Event::EnterKey(SUPER));
            assert_eq!(colors(), grouped);

            tap(server, RIGHT_BRACE, 19);
            resize_pair([(&mut left, RED, 480), (&mut right, GREEN, 480)]);
            server.input(Key(SUPER, false, 21));
            keys(&mut right, &[(SUPER, false, 21)]);
            assert_eq!(colors(), columns);
            tap(server, A, 22);
            pair(&mut right, A, 22);
            keys(&mut left, &[]);
        },
    );
}
