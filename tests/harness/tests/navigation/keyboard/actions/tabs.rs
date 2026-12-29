use super::grouping::{LEFT_BRACE, columns};
use super::monocle::tile;
use super::sizing::{R, rows};
use super::{
    A, BTN_LEFT, Button, Client, Event, GREEN, Key, Motion, Path, RED, SHIFT, SUPER, Server,
    Surface, desktop, keys, pair, pixel, tap,
};

const TAB: u32 = 15;
const UP: u32 = 103;
const DOWN: u32 = 108;

fn shown(server: &Server, app: &mut Client, color: [u8; 3]) {
    tile(app, 320, color);
    server.call(move |s| {
        for y in [0, 159, 160, 479] {
            assert_eq!(pixel(s, 0, 0, y), color);
            assert_eq!(pixel(s, 0, 319, y), color);
            assert!(![RED, GREEN].contains(&pixel(s, 0, 320, y)));
        }
    });
}

fn tabs(runtime: &Path, server: &Server) -> (Client, Client) {
    let (mut top, mut bottom) = columns(runtime, server);
    server.input(Key(SUPER, true, 2));
    tap(server, LEFT_BRACE, 3);
    rows(server, &mut top, &mut bottom, 320, 240);
    server.input(Key(SHIFT, true, 5));
    tap(server, R, 6);
    rows(server, &mut top, &mut bottom, 320, 160);
    server.input(Key(SHIFT, false, 8));
    tap(server, TAB, 9);
    shown(server, &mut bottom, GREEN);
    top.take("hidden tab", |e| matches!(e, Event::LeftOutput(_)));
    server.input(Key(SUPER, false, 11));
    keys(
        &mut bottom,
        &[
            (SUPER, true, 2),
            (SHIFT, true, 5),
            (SHIFT, false, 8),
            (SUPER, false, 11),
        ],
    );
    assert_eq!(bottom.client.keyboard_focus(), Some(Surface::Toplevel));
    (top, bottom)
}

fn cycle(
    server: &Server,
    from: &mut Client,
    to: &mut Client,
    color: [u8; 3],
    arrow: u32,
    time: u32,
) {
    server.input(Key(SUPER, true, time));
    tap(server, arrow, time + 1);
    shown(server, to, color);
    from.take("outgoing tab", |e| matches!(e, Event::LeftOutput(_)));
    from.expect(Event::KeyboardFocus(false));
    to.output();
    to.expect(Event::KeyboardFocus(true));
    to.expect(Event::EnterKey(SUPER));
    server.input(Key(SUPER, false, time + 3));
    keys(to, &[(SUPER, false, time + 3)]);
    assert!(!to.pending.iter().any(|e| matches!(e, Event::EnterKey(_))));
    tap(server, A, time + 4);
    pair(to, A, time + 4);
    keys(from, &[(SUPER, true, time)]);
    assert_eq!(from.client.keyboard_focus(), None);
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn arrows_wrap_then_tab_restores_the_requested_split() {
    desktop(
        "keyboard::actions::tabs::arrows_wrap_then_tab_restores_the_requested_split",
        |runtime, server| {
            let (mut top, mut bottom) = tabs(runtime, server);
            cycle(server, &mut bottom, &mut top, RED, DOWN, 12);
            cycle(server, &mut top, &mut bottom, GREEN, UP, 18);
            server.input(Key(SUPER, true, 24));
            tap(server, TAB, 25);
            rows(server, &mut top, &mut bottom, 320, 160);
            server.input(Key(SUPER, false, 27));
            keys(&mut bottom, &[(SUPER, true, 24), (SUPER, false, 27)]);
            tap(server, A, 28);
            pair(&mut bottom, A, 28);
            keys(&mut top, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn hidden_tab_waits_for_the_owner_to_close() {
    desktop(
        "keyboard::actions::tabs::hidden_tab_waits_for_the_owner_to_close",
        |runtime, server| {
            let (mut top, mut bottom) = tabs(runtime, server);
            top.sync();
            let serial = top.client.pending_configure();
            top.client.request_frame().unwrap();
            top.sync();

            // Click in the old top row and present another frame while its
            // callback is outstanding. Only the bottom client can respond.
            server.input(Motion(160., 80., 12));
            bottom.expect(Event::PointerEnter { x: 160., y: 80. });
            server.input(Button(BTN_LEFT, true, 13));
            server.input(Button(BTN_LEFT, false, 14));
            bottom.left_button(true, 13);
            bottom.left_button(false, 14);
            tap(server, A, 15);
            pair(&mut bottom, A, 15);
            server.input(Motion(800., 240., 17));
            bottom.client.request_frame().unwrap();
            bottom.expect(Event::Frame(0));
            keys(&mut top, &[]);
            assert_eq!(top.client.pending_configure(), serial);
            assert!(!top.pending.iter().any(|e| matches!(
                e,
                Event::Frame(_)
                    | Event::KeyboardFocus(_)
                    | Event::EnterKey(_)
                    | Event::PointerEnter { .. }
                    | Event::Button { .. }
            )));

            bottom.client.close().unwrap();
            shown(server, &mut top, RED);
            top.expect(Event::Frame(0));
            top.output();
            top.expect(Event::KeyboardFocus(true));
            tap(server, A, 18);
            pair(&mut top, A, 18);
        },
    );
}
