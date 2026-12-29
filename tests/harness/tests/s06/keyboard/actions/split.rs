use yambaru_core::layout::Mode;

use super::expansion::steady;
use super::grouping::{LEFT_BRACE, columns};
use super::sizing::{R, rows};
use super::{
    A, BLUE, Client, Event, GREEN, Key, RED, SHIFT, SPACE, SUPER, Server, Surface, desktop, head,
    keys, pair, pixel, resize, resize_pair, tap,
};

const TAB: u32 = 15;
const CTRL: u32 = 29;
const B: u32 = 48;
const UP: u32 = 103;
const LEFT: u32 = 105;
const RIGHT: u32 = 106;
const DOWN: u32 = 108;

fn painted<const N: usize>(server: &Server, mode: Mode, tiles: [([u8; 3], [usize; 4]); N]) {
    server.call(move |s| {
        let (output, workspace) = head(s, 0);
        assert_eq!(
            s.displayed_workspace(output),
            Some((workspace, mode, false))
        );
        assert_eq!(
            s.displayed_tab(s.workspace_keyboard().unwrap().1.unwrap()),
            None
        );
        for (color, [left, top, right, bottom]) in tiles {
            for x in [left, right] {
                for y in [top, bottom] {
                    assert_eq!(pixel(s, 0, x, y), color, "at ({x}, {y})");
                }
            }
        }
    });
}

fn edit(server: &Server, app: &mut Client, modifier: u32, time: u32) {
    server.input(Key(SUPER, true, time));
    server.input(Key(modifier, true, time + 1));
    tap(server, B, time + 2);
    server.input(Key(modifier, false, time + 4));
    server.input(Key(SUPER, false, time + 5));
    keys(
        app,
        &[
            (SUPER, true, time),
            (modifier, true, time + 1),
            (modifier, false, time + 4),
            (SUPER, false, time + 5),
        ],
    );
}

fn tab(server: &Server, first: &mut Client, second: &mut Client) {
    resize([(second, GREEN, 426, 480)]);
    first.take("hidden tab", |e| matches!(e, Event::LeftOutput(_)));
    server.call(|s| {
        let target = s.workspace_keyboard().unwrap().1.unwrap();
        assert_eq!(s.displayed_tab(target), Some((2, 2)));
        for y in [0, 479] {
            assert_eq!(pixel(s, 0, 0, y), GREEN);
            assert_eq!(pixel(s, 0, 425, y), GREEN);
            assert!(![RED, GREEN].contains(&pixel(s, 0, 426, y)));
        }
    });
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn rotation_and_ratio_survive_a_return_to_tabs() {
    desktop(
        "keyboard::actions::split::rotation_and_ratio_survive_a_return_to_tabs",
        |runtime, server| {
            let (mut first, mut second) = columns(runtime, server);
            server.input(Key(SUPER, true, 2));
            tap(server, LEFT_BRACE, 3);
            rows(server, &mut first, &mut second, 320, 240);
            tap(server, R, 5);
            rows(server, &mut first, &mut second, 426, 240);
            tap(server, TAB, 7);
            tab(server, &mut first, &mut second);

            tap(server, B, 9);
            resize_pair([(&mut first, RED, 480), (&mut second, GREEN, 480)]);
            first.output();
            server.input(Key(SUPER, false, 11));
            keys(&mut second, &[(SUPER, true, 2), (SUPER, false, 11)]);
            painted(
                server,
                Mode::Split,
                [(RED, [0, 0, 319, 479]), (GREEN, [320, 0, 639, 479])],
            );

            edit(server, &mut second, SHIFT, 12);
            rows(server, &mut first, &mut second, 640, 240);
            for (time, divider) in [(18, 160), (24, 320), (30, 240), (36, 160)] {
                edit(server, &mut second, CTRL, time);
                rows(server, &mut first, &mut second, 640, divider);
            }

            // Rotating the 1:2 fork gives the fractional pixel to the trailing
            // tile.
            let thirds = |first: &mut Client, second: &mut Client| {
                resize([(first, RED, 213, 480), (second, GREEN, 427, 480)]);
                painted(
                    server,
                    Mode::Split,
                    [(RED, [0, 0, 212, 479]), (GREEN, [213, 0, 639, 479])],
                );
            };
            edit(server, &mut second, SHIFT, 42);
            thirds(&mut first, &mut second);

            server.input(Key(SUPER, true, 48));
            tap(server, B, 49);
            tab(server, &mut first, &mut second);
            tap(server, TAB, 51);
            rows(server, &mut first, &mut second, 426, 240);
            first.output();
            tap(server, B, 53);
            thirds(&mut first, &mut second);
            tap(server, SPACE, 55);
            rows(server, &mut first, &mut second, 426, 240);
            server.input(Key(SUPER, false, 57));
            keys(&mut second, &[(SUPER, true, 48), (SUPER, false, 57)]);
            tap(server, A, 58);
            pair(&mut second, A, 58);
            keys(&mut first, &[]);
        },
    );
}

fn focus(server: &Server, from: &mut Client, to: &mut Client, arrow: u32, time: u32) {
    server.input(Key(SUPER, true, time));
    tap(server, arrow, time + 1);
    from.expect(Event::KeyboardFocus(false));
    to.expect(Event::KeyboardFocus(true));
    to.expect(Event::EnterKey(SUPER));
    server.input(Key(SUPER, false, time + 3));
    keys(to, &[(SUPER, false, time + 3)]);
    tap(server, A, time + 4);
    pair(to, A, time + 4);
    keys(from, &[(SUPER, true, time)]);
    assert_eq!(from.client.keyboard_focus(), None);
    assert_eq!(to.client.keyboard_focus(), Some(Surface::Toplevel));
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn new_client_splits_the_focused_tile_and_edits_only_its_fork() {
    desktop(
        "keyboard::actions::split::new_client_splits_the_focused_tile_and_edits_only_its_fork",
        |runtime, server| {
            let (mut left, mut right) = columns(runtime, server);
            // Both layout changes keep the two existing buffer sizes. Wait for
            // presentation instead of a resize that neither client needs.
            let halves = [(RED, [0, 0, 319, 479]), (GREEN, [320, 0, 639, 479])];
            server.input(Key(SUPER, true, 2));
            server.refresh(|s| s.input(Key(SPACE, true, 3)));
            server.input(Key(SPACE, false, 4));
            painted(server, Mode::Master, halves);
            server.refresh(|s| s.input(Key(B, true, 5)));
            // A repeated down after presentation and a late release are
            // consumed.
            server.input(Key(B, true, 6));
            server.input(Key(SUPER, false, 7));
            server.input(Key(B, false, 8));
            keys(&mut right, &[(SUPER, true, 2), (SUPER, false, 7)]);
            steady(&right, Surface::Toplevel);
            painted(server, Mode::Split, halves);

            focus(server, &mut right, &mut left, LEFT, 9);
            let mut lower = Client::configured(runtime, "Lower", 320, 240);
            assert!(lower.client.ack_configure());
            let frame = lower.client.commit_acked(320, 240, BLUE).unwrap();
            resize([(&mut left, RED, 320, 240)]);
            lower.expect(Event::Frame(frame));
            lower.output();
            left.expect(Event::KeyboardFocus(false));
            lower.expect(Event::KeyboardFocus(true));
            let stacked = |divider| {
                painted(
                    server,
                    Mode::Split,
                    [
                        (RED, [0, 0, 319, divider - 1]),
                        (BLUE, [0, divider, 319, 479]),
                        (GREEN, [320, 0, 639, 479]),
                    ],
                );
            };
            stacked(240);
            focus(server, &mut lower, &mut left, UP, 15);
            edit(server, &mut left, CTRL, 21);
            resize_pair([(&mut left, RED, 320), (&mut lower, BLUE, 160)]);
            stacked(320);
            focus(server, &mut left, &mut lower, DOWN, 27);
            edit(server, &mut lower, SHIFT, 33);
            resize([(&mut left, RED, 213, 480), (&mut lower, BLUE, 107, 480)]);
            let nested = [
                (RED, [0, 0, 212, 479]),
                (BLUE, [213, 0, 319, 479]),
                (GREEN, [320, 0, 639, 479]),
            ];
            painted(server, Mode::Split, nested);
            focus(server, &mut lower, &mut right, RIGHT, 39);

            // Master kept its own order while the new tile joined the left
            // fork.
            server.input(Key(SUPER, true, 45));
            tap(server, SPACE, 46);
            resize([
                (&mut left, RED, 320, 480),
                (&mut right, GREEN, 320, 240),
                (&mut lower, BLUE, 320, 240),
            ]);
            painted(
                server,
                Mode::Master,
                [
                    (RED, [0, 0, 319, 479]),
                    (GREEN, [320, 0, 639, 239]),
                    (BLUE, [320, 240, 639, 479]),
                ],
            );
            tap(server, B, 48);
            resize([
                (&mut left, RED, 213, 480),
                (&mut right, GREEN, 320, 480),
                (&mut lower, BLUE, 107, 480),
            ]);
            painted(server, Mode::Split, nested);
            server.input(Key(SUPER, false, 50));
            keys(&mut right, &[(SUPER, true, 45), (SUPER, false, 50)]);
            tap(server, A, 51);
            pair(&mut right, A, 51);
            for app in [&mut left, &mut lower, &mut right] {
                keys(app, &[]);
                assert!(
                    !app.pending
                        .iter()
                        .any(|event| matches!(event, Event::EnterKey(_) | Event::KeyboardFocus(_)))
                );
            }
        },
    );
}
