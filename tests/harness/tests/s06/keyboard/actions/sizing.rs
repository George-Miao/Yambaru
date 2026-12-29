use super::expansion::steady;
use super::grouping::{LEFT_BRACE, columns};
use super::{
    A, Client, GREEN, Key, RED, SHIFT, SPACE, SUPER, Server, Surface, desktop, keys, pair, pixel,
    resize_pair, resize_tiles, tap,
};

const W: u32 = 17;
pub(super) const R: u32 = 19;
const CTRL: u32 = 29;

pub(super) fn rows(server: &Server, top: &mut Client, bottom: &mut Client, width: i32, split: i32) {
    resize_tiles(width, [(top, RED, split), (bottom, GREEN, 480 - split)]);
    server.call(move |s| {
        let x = width as usize;
        let y = split as usize;
        for edge in [0, x - 1] {
            assert_eq!(pixel(s, 0, edge, 0), RED);
            assert_eq!(pixel(s, 0, edge, y - 1), RED);
            assert_eq!(pixel(s, 0, edge, y), GREEN);
            assert_eq!(pixel(s, 0, edge, 479), GREEN);
        }
        if x < 640 {
            for row in [y - 1, y] {
                assert!(![RED, GREEN].contains(&pixel(s, 0, x, row)));
            }
        }
    });
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn column_and_row_presets_survive_fit_and_layout_changes() {
    desktop(
        "keyboard::actions::sizing::column_and_row_presets_survive_fit_and_layout_changes",
        |runtime, server| {
            let (mut top, mut bottom) = columns(runtime, server);
            server.input(Key(SUPER, true, 2));
            // A lone tile cannot reserve a height for its future group.
            server.input(Key(SHIFT, true, 3));
            tap(server, R, 4);
            server.input(Key(SHIFT, false, 6));
            keys(
                &mut bottom,
                &[(SUPER, true, 2), (SHIFT, true, 3), (SHIFT, false, 6)],
            );
            steady(&bottom, Surface::Toplevel);
            tap(server, LEFT_BRACE, 7);
            rows(server, &mut top, &mut bottom, 320, 240);

            server.input(Key(SHIFT, true, 9));
            for (time, split) in [(10, 160), (12, 320), (14, 240), (16, 160)] {
                tap(server, R, time);
                rows(server, &mut top, &mut bottom, 320, split);
            }
            server.input(Key(SHIFT, false, 18));
            tap(server, R, 19);
            rows(server, &mut top, &mut bottom, 426, 160);
            server.input(Key(W, true, 21));
            rows(server, &mut top, &mut bottom, 640, 160);
            // Another down after presentation is still the same press.
            server.input(Key(W, true, 22));
            server.input(Key(W, false, 23));
            keys(&mut bottom, &[(SHIFT, true, 9), (SHIFT, false, 18)]);
            steady(&bottom, Surface::Toplevel);
            tap(server, W, 24);
            rows(server, &mut top, &mut bottom, 426, 160);

            tap(server, SPACE, 26);
            resize_pair([(&mut top, RED, 480), (&mut bottom, GREEN, 480)]);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 319, 240), RED);
                assert_eq!(pixel(s, 0, 320, 240), GREEN);
            });
            tap(server, SPACE, 28);
            rows(server, &mut top, &mut bottom, 426, 160);
            for (time, width) in [(30, 213), (32, 320)] {
                tap(server, R, time);
                rows(server, &mut top, &mut bottom, width, 160);
            }
            server.input(Key(CTRL, true, 34));
            tap(server, R, 35);
            rows(server, &mut top, &mut bottom, 320, 240);
            server.input(Key(CTRL, false, 37));
            server.input(Key(SUPER, false, 38));
            keys(
                &mut bottom,
                &[(CTRL, true, 34), (CTRL, false, 37), (SUPER, false, 38)],
            );
            steady(&bottom, Surface::Toplevel);
            tap(server, A, 39);
            pair(&mut bottom, A, 39);
            keys(&mut top, &[]);
        },
    );
}
