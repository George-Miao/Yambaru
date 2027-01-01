use super::expansion::{View, accept, steady};
use super::{
    A, BLUE, Client, Event, GREEN, Key, Motion, RED, SHIFT, SPACE, SUPER, Server, Surface, desktop,
    editor, keys, pair, pixel, reset, tap, window,
};
use crate::server::attach;

const M: u32 = 50;
const LEFT: u32 = 105;
const RIGHT: u32 = 106;

fn shifted(server: &Server, app: &mut Client, code: u32, time: u32) {
    server.input(Key(SUPER, true, time));
    server.input(Key(SHIFT, true, time + 1));
    tap(server, code, time + 2);
    server.input(Key(SHIFT, false, time + 4));
    server.input(Key(SUPER, false, time + 5));
    keys(
        app,
        &[
            (SUPER, true, time),
            (SHIFT, true, time + 1),
            (SHIFT, false, time + 4),
            (SUPER, false, time + 5),
        ],
    );
}

pub(super) fn tile(app: &mut Client, width: i32, color: [u8; 3]) {
    // A returning tile can have a deactivation configure of the same size.
    // Match the serial we can actually acknowledge after the shortcut.
    app.sync();
    let serial = app.client.pending_configure().expect("tile configure");
    app.expect(Event::Configure {
        serial,
        width,
        height: 480,
    });
    assert!(!app.client.maximized());
    assert!(!app.client.fullscreen_configured());
    assert!(app.client.ack_configure());
    attach(app, width, color);
}

fn cycle(
    server: &Server,
    from: &mut Client,
    to: &mut Client,
    resize: Option<[u8; 3]>,
    arrow: u32,
    time: u32,
) {
    server.input(Key(SUPER, true, time));
    tap(server, arrow, time + 1);
    if let Some(color) = resize {
        tile(to, 640, color);
    }
    from.expect(Event::KeyboardFocus(false));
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
fn arrows_wrap_and_space_restores_the_strip() {
    desktop(
        "keyboard::actions::monocle::arrows_wrap_and_space_restores_the_strip",
        |runtime, server| {
            let mut first = window(runtime, server, 0, "First", RED);
            let mut middle = window(runtime, server, 0, "Middle", GREEN);
            let mut last = window(runtime, server, 0, "Last", BLUE);
            last.expect(Event::KeyboardFocus(true));
            for app in [&mut first, &mut middle, &mut last] {
                reset(app);
            }
            server.input(Motion(800., 240., 1));
            let colors = || server.call(|s| [100, 400, 540].map(|x| pixel(s, 0, x, 120)));
            let strip = colors();
            assert_eq!(&strip[..2], &[GREEN, BLUE]);
            assert_ne!(strip[2], BLUE);

            shifted(server, &mut last, M, 2);
            tile(&mut last, 640, BLUE);
            assert_eq!(colors(), [BLUE; 3]);
            middle.take("hidden column", |e| matches!(e, Event::LeftOutput(_)));
            middle.client.request_frame().unwrap();
            middle.sync();

            // Three columns distinguish wrapping from reversing direction.
            cycle(server, &mut last, &mut first, Some(RED), RIGHT, 8);
            assert_eq!(colors(), [RED; 3]);
            // The returning tile already committed at monocle size.
            cycle(server, &mut first, &mut last, None, LEFT, 14);
            assert_eq!(colors(), [BLUE; 3]);
            keys(&mut middle, &[]);
            assert!(!middle.pending.iter().any(|e| matches!(
                e,
                Event::Frame(0) | Event::KeyboardFocus(_) | Event::EnterKey(_)
            )));

            server.input(Key(SUPER, true, 20));
            tap(server, SPACE, 21);
            tile(&mut last, 320, BLUE);
            middle.expect(Event::Frame(0));
            assert!(
                !middle
                    .pending
                    .iter()
                    .any(|e| matches!(e, Event::Configure { .. }))
            );
            server.input(Key(SUPER, false, 23));
            keys(&mut last, &[(SUPER, true, 20), (SUPER, false, 23)]);
            assert_eq!(colors(), strip);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn a_late_first_buffer_cannot_cover_a_new_keyboard_choice() {
    desktop(
        "keyboard::actions::monocle::a_late_first_buffer_cannot_cover_a_new_keyboard_choice",
        |runtime, server| {
            let mut first = window(runtime, server, 0, "First", RED);
            let mut previous = editor(runtime, server, GREEN);
            reset(&mut first);
            reset(&mut previous);
            shifted(server, &mut previous, M, 1);
            tile(&mut previous, 640, GREEN);
            let mut late = Client::configured(runtime, "Late", 640, 480);
            assert!(late.client.ack_configure());
            assert_eq!(server.call(|s| pixel(s, 0, 400, 120)), GREEN);
            cycle(server, &mut previous, &mut first, Some(RED), RIGHT, 7);
            let frame = late.client.commit_acked(640, 480, BLUE).unwrap();
            late.sync();
            tap(server, A, 13);
            pair(&mut first, A, 13);
            keys(&mut late, &[]);
            assert!(!late.pending.contains(&Event::KeyboardFocus(true)));
            assert!(!late.pending.contains(&Event::Frame(frame)));
            assert_eq!(server.call(|s| pixel(s, 0, 400, 120)), RED);
            cycle(server, &mut first, &mut late, None, LEFT, 15);
            late.expect(Event::Frame(frame));
            assert_eq!(server.call(|s| pixel(s, 0, 400, 120)), BLUE);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn focused_float_stays_above_the_tile() {
    desktop(
        "keyboard::actions::monocle::focused_float_stays_above_the_tile",
        |runtime, server| {
            let mut peer = window(runtime, server, 0, "Peer", RED);
            let mut overlay = editor(runtime, server, GREEN);
            peer.expect(Event::KeyboardFocus(false));
            reset(&mut peer);
            reset(&mut overlay);
            server.input(Motion(800., 240., 1));
            shifted(server, &mut overlay, SPACE, 2);
            accept(&mut overlay, View::Normal(320, 360));
            let colors = || {
                server.call(|s| {
                    [
                        (159, 240),
                        (160, 60),
                        (479, 419),
                        (480, 240),
                        (240, 59),
                        (240, 420),
                    ]
                    .map(|(x, y)| pixel(s, 0, x, y))
                })
            };
            let strip = colors();
            assert_eq!(&strip[..3], &[RED, GREEN, GREEN]);
            assert_ne!(strip[3], RED);

            shifted(server, &mut overlay, M, 8);
            tile(&mut peer, 640, RED);
            assert_eq!(colors(), [RED, GREEN, GREEN, RED, RED, RED]);
            tap(server, A, 14);
            pair(&mut overlay, A, 14);
            shifted(server, &mut overlay, M, 16);
            tile(&mut peer, 320, RED);
            assert_eq!(colors(), strip);
            keys(&mut peer, &[]);
            steady(&overlay, Surface::Toplevel);
        },
    );
}
