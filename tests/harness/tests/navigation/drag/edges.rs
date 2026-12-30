use std::path::Path;
use std::process::Command;

use yambaru::TestInput::{Button, Key, Motion};
use yambaru_harness::{ClientEvent as Event, Surface};
use yambaru_wayland::Session;
use yambaru_wayland::keyboard::Profile;
use yambaru_wayland::native::Event as Input;

use super::{
    Client, GREEN, RED, RIGHT, SHIFT, SUPER, Server, no_shell_edges, pixel, release, reset, run,
    send, window,
};
use crate::{BLUE, isolated, server};

const STACK_LEFT: u32 = 26;
const R: u32 = 19;
const VERTICAL: u32 = 47;

fn click(server: &Server, time: u32) {
    server.input(Button(RIGHT, true, time));
    server.input(Button(RIGHT, false, time + 10));
}

fn unchanged(app: &mut Client) {
    no_shell_edges(app);
    assert!(
        !app.pending.iter().any(|event| matches!(
            event,
            Event::Configure { .. } | Event::KeyboardFocus(_) | Event::LeftOutput(_)
        )),
        "{}: {:?}",
        app.name,
        app.pending
    );
}

// Both rows must submit before either can wait for the new frame.
fn present<const N: usize>(tiles: [(&mut Client, [u8; 3], i32, i32); N]) {
    let frames = tiles.map(|(app, color, w, h)| {
        app.configure(w, h);
        assert!(!app.client.maximized());
        assert!(!app.client.fullscreen_configured());
        assert!(app.client.ack_configure());
        let id = app.client.commit_acked(w, h, color).unwrap();
        (app, id)
    });
    for (app, id) in frames {
        app.expect(Event::Frame(id));
        unchanged(app);
    }
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn side_fit_restores_the_dragged_width_without_taking_focus() {
    run(
        "drag::edges::side_fit_restores_the_dragged_width_without_taking_focus",
        |runtime, server| {
            let mut tile = window(runtime, server, 1, "Tile", RED);
            let mut editor = window(runtime, server, 0, "Editor", GREEN);
            editor.expect(Event::KeyboardFocus(true));
            reset(&mut tile);
            reset(&mut editor);
            server.input(Motion(954., 240., 1));
            server.input(Key(SUPER, true, 2));
            server.input(Button(RIGHT, true, 3));
            server.input(Motion(994., 240., 4));
            server.input(Button(RIGHT, false, 5));
            present([(&mut tile, RED, 360, 480)]);
            let narrow = || {
                server.call(|s| {
                    assert_eq!(pixel(s, 1, 539, 120), RED);
                    assert_ne!(pixel(s, 1, 540, 120), RED);
                });
            };
            narrow();

            // Ten logical pixels are fifteen physical pixels on this head.
            server.input(Motion(990., 240., 10));
            server.input(Button(RIGHT, true, 20));
            release(server, RIGHT, 30);
            unchanged(&mut tile);
            narrow();
            server.input(Motion(990., 244., 40));
            server.input(Button(RIGHT, true, 50));
            unchanged(&mut tile);
            server.call(|s| assert_ne!(pixel(s, 1, 959, 120), RED));
            server.input(Button(RIGHT, false, 60));
            present([(&mut tile, RED, 640, 480)]);
            server.call(|s| assert_eq!(pixel(s, 1, 959, 120), RED));

            server.input(Motion(646., 240., 70));
            click(server, 80);
            click(server, 110);
            server.input(Key(SUPER, false, 121));
            present([(&mut tile, RED, 360, 480)]);
            narrow();
            unchanged(&mut editor);
            assert_eq!(editor.client.keyboard_focus(), Some(Surface::Toplevel));
            assert_eq!(tile.client.keyboard_focus(), None);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn grouped_edges_follow_the_strip_orientation() {
    isolated(
        "drag::edges::grouped_edges_follow_the_strip_orientation",
        |_, exe| Command::new(exe),
        |runtime| {
            server::run_with(runtime, Session::bind_desktop_headless, |server| {
                groups(runtime, server)
            })
        },
    );
}

fn groups(runtime: &Path, server: &Server) {
    let profile = Profile::desktop().prepare().unwrap();
    server.call(move |s| s.install_keyboard(profile));
    let mut first = window(runtime, server, 0, "First", RED);
    let mut second = window(runtime, server, 0, "Second", GREEN);
    second.expect(Event::KeyboardFocus(true));
    reset(&mut first);
    reset(&mut second);
    let tap = |key, time| {
        server.input(Key(key, true, time));
        server.input(Key(key, false, time + 1));
    };
    let cycle = |time| {
        server.input(Key(SHIFT, true, time));
        tap(R, time + 1);
        server.input(Key(SHIFT, false, time + 3));
    };
    server.input(Key(SUPER, true, 1));
    tap(STACK_LEFT, 2);
    present([(&mut first, RED, 320, 240), (&mut second, GREEN, 320, 240)]);
    cycle(4);
    present([(&mut first, RED, 320, 160), (&mut second, GREEN, 320, 320)]);
    server.call(|s| {
        assert_eq!(pixel(s, 0, 80, 159), RED);
        assert_eq!(pixel(s, 0, 80, 160), GREEN);
    });
    // Only a short diagonal separates these presses, but they land on
    // different sides of the same corner.
    server.input(Motion(314., 152., 8));
    click(server, 9);
    server.input(Motion(312., 155., 20));
    click(server, 21);
    unchanged(&mut first);
    unchanged(&mut second);
    // Reset from the other row's bottom edge, not the keyboard owner.
    server.input(Motion(160., 156., 32));
    click(server, 33);
    click(server, 45);
    present([(&mut first, RED, 320, 240), (&mut second, GREEN, 320, 240)]);
    server.call(|s| {
        assert_eq!(pixel(s, 0, 80, 239), RED);
        assert_eq!(pixel(s, 0, 80, 240), GREEN);
    });

    tap(VERTICAL, 60);
    present([(&mut first, RED, 640, 240), (&mut second, GREEN, 640, 240)]);
    tap(STACK_LEFT, 62);
    present([(&mut first, RED, 320, 240), (&mut second, GREEN, 320, 240)]);
    cycle(64);
    present([(&mut first, RED, 214, 240), (&mut second, GREEN, 426, 240)]);
    server.call(|s| {
        assert_eq!(pixel(s, 0, 213, 80), RED);
        assert_eq!(pixel(s, 0, 214, 80), GREEN);
    });
    server.input(Motion(218., 160., 70));
    click(server, 80);
    click(server, 100);
    present([(&mut first, RED, 320, 240), (&mut second, GREEN, 320, 240)]);
    server.call(|s| {
        assert_eq!(pixel(s, 0, 319, 80), RED);
        assert_eq!(pixel(s, 0, 320, 80), GREEN);
        assert_ne!(pixel(s, 0, 80, 400), RED);
    });
    server.input(Motion(160., 6., 120));
    click(server, 130);
    click(server, 150);
    server.input(Key(SUPER, false, 161));
    present([(&mut first, RED, 320, 480), (&mut second, GREEN, 320, 480)]);
    server.call(|s| {
        assert_eq!(pixel(s, 0, 319, 479), RED);
        assert_eq!(pixel(s, 0, 320, 479), GREEN);
    });
    assert_eq!(second.client.keyboard_focus(), Some(Surface::Toplevel));
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn the_viewport_clip_is_not_a_tile_edge() {
    run(
        "drag::edges::the_viewport_clip_is_not_a_tile_edge",
        |runtime, server| {
            let mut apps = [("Left", RED), ("Middle", GREEN), ("Right", BLUE)]
                .map(|(name, color)| window(runtime, server, 0, name, color));
            apps[2].expect(Event::KeyboardFocus(true));
            apps.iter_mut().for_each(reset);
            // Centering the focused column puts the green tile at x = -160.
            let clipped = || {
                server.call(|s| {
                    assert_eq!(pixel(s, 0, 0, 160), GREEN);
                    assert_eq!(pixel(s, 0, 159, 160), GREEN);
                    assert_eq!(pixel(s, 0, 160, 160), BLUE);
                })
            };
            clipped();
            server.input(Motion(4., 240., 1));
            server.input(Key(SUPER, true, 2));
            click(server, 10);
            server.input(Button(RIGHT, true, 30));
            release(server, RIGHT, 40);
            server.input(Key(SUPER, false, 41));
            apps.iter_mut().for_each(unchanged);
            clipped();
        },
    );
}

fn edge(runtime: &Path, server: &Server) -> Client {
    let mut app = window(runtime, server, 0, "Edge", RED);
    app.expect(Event::KeyboardFocus(true));
    reset(&mut app);
    server.input(Motion(314., 240., 1));
    app
}

fn narrow(server: &Server, app: &mut Client) {
    unchanged(app);
    server.call(|s| {
        // Avoid the transient resize guide at the old edge.
        assert_eq!(pixel(s, 0, 300, 160), RED);
        assert_ne!(pixel(s, 0, 400, 160), RED);
    });
}

fn client_clicks(server: &Server, app: &mut Client, start: u32) {
    click(server, start);
    click(server, start + 20);
    for (index, down) in [true, false, true, false].into_iter().enumerate() {
        let Event::Button {
            button,
            pressed,
            time,
            ..
        } = app.take("secondary button", |e| matches!(e, Event::Button { .. }))
        else {
            unreachable!()
        };
        assert_eq!(
            (button, pressed, time),
            (RIGHT, down, start + index as u32 * 10)
        );
    }
    narrow(server, app);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn client_clicks_timeout_and_other_keys() {
    run(
        "drag::edges::client_clicks_timeout_and_other_keys",
        |runtime, server| {
            let mut app = edge(runtime, server);
            client_clicks(server, &mut app, 10);
            server.input(Key(SUPER, true, 50));
            click(server, 60);
            // Press to press is 401 ms, but release to press is just 391 ms.
            click(server, 461);
            narrow(server, &mut app);
            server.input(Key(30, true, 480));
            server.input(Key(30, false, 481));
            click(server, 500);
            narrow(server, &mut app);
            // The interior supports drags, not double-click sizing.
            server.input(Motion(306., 240., 520));
            click(server, 530);
            click(server, 550);
            server.input(Key(SUPER, false, 561));
            narrow(server, &mut app);
            let keys = app.pending.iter().filter_map(|event| match event {
                Event::Key {
                    key: 30,
                    pressed,
                    time,
                    ..
                } => Some((*pressed, *time)),
                _ => None,
            });
            assert!(keys.eq([(true, 480), (false, 481)]));

            server.input(Motion(314., 240., 570));
            app.client.inhibit_shortcuts().unwrap();
            app.expect(Event::ShortcutsInhibited(true));
            server.input(Key(SUPER, true, 571));
            client_clicks(server, &mut app, 580);
            server.input(Key(SUPER, false, 611));
            app.client.release_shortcuts().unwrap();
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn leaving_the_click_radius_or_cancelling_retires_the_pair() {
    run(
        "drag::edges::leaving_the_click_radius_or_cancelling_retires_the_pair",
        |runtime, server| {
            let mut app = edge(runtime, server);
            server.input(Key(SUPER, true, 2));
            click(server, 10);
            // Both components are below four, but the excursion exceeds the
            // radius.
            server.input(Button(RIGHT, true, 30));
            server.input(Motion(317., 243., 31));
            server.input(Motion(314., 240., 32));
            server.input(Button(RIGHT, false, 33));
            narrow(server, &mut app);
            click(server, 40);
            narrow(server, &mut app);
            server.input(Motion(314., 245., 51));
            server.input(Motion(314., 240., 52));
            click(server, 60);
            narrow(server, &mut app);
            server.input(Button(RIGHT, true, 80));
            server.input(Key(1, true, 81));
            server.input(Key(1, false, 82));
            server.input(Button(RIGHT, false, 83));
            click(server, 90);
            narrow(server, &mut app);
            click(server, 110);
            server.input(Key(SUPER, false, 121));
            present([(&mut app, RED, 640, 480)]);
            server.call(|s| assert_eq!(pixel(s, 0, 639, 160), RED));
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn an_interrupted_click_is_not_a_drag_and_a_held_second_press_can_finish() {
    run(
        "drag::edges::an_interrupted_click_is_not_a_drag_and_a_held_second_press_can_finish",
        |runtime, server| {
            let mut app = edge(runtime, server);
            server.input(Key(SUPER, true, 2));
            click(server, 10);
            server.input(Button(RIGHT, true, 30));
            server.input(Button(super::BTN_LEFT, true, 31));
            server.input(Motion(316., 240., 32));
            server.input(Button(super::BTN_LEFT, false, 33));
            release(server, RIGHT, 34);
            narrow(server, &mut app);
            click(server, 50);
            narrow(server, &mut app);
            server.input(Button(RIGHT, true, 350));
            release(server, RIGHT, 751);
            server.input(Key(SUPER, false, 752));
            present([(&mut app, RED, 640, 480)]);
            server.input(Motion(635., 240., 760));
            server.input(Key(SUPER, true, 761));
            click(server, 770);
            click(server, 800);
            server.input(Key(SUPER, false, 811));
            present([(&mut app, RED, 320, 480)]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn popup_presented_and_dismissed_between_clicks_breaks_the_pair() {
    run(
        "drag::edges::popup_presented_and_dismissed_between_clicks_breaks_the_pair",
        |runtime, server| {
            let mut app = edge(runtime, server);
            server.input(Key(SUPER, true, 2));
            // The non-grabbing popup covers x = 65..97, y = 69..93.
            server.input(Button(RIGHT, true, 3));
            server.input(Motion(82., 80., 4));
            release(server, RIGHT, 5);
            present([(&mut app, RED, 88, 480)]);
            click(server, 10);
            let (_, _, popup) = app.client.show_children().unwrap();
            app.expect(Event::Frame(popup));
            app.expect(Event::PointerFocus(Some(Surface::Popup)));
            reset(&mut app);
            app.client.dismiss_popup().unwrap();
            // Role destruction can return the pointer before the popup-free
            // image replaces its obstruction on screen.
            app.client.request_frame().unwrap();
            app.expect(Event::Frame(0));
            app.expect(Event::PointerFocus(Some(Surface::Toplevel)));
            click(server, 40);
            unchanged(&mut app);
            server.call(|session| assert_ne!(pixel(session, 0, 160, 240), RED));
            click(server, 60);
            server.input(Key(SUPER, false, 71));
            present([(&mut app, RED, 640, 480)]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn presses_share_a_device_and_wrap_event_time() {
    run(
        "drag::edges::presses_share_a_device_and_wrap_event_time",
        |runtime, server| {
            let mut app = edge(runtime, server);
            let native = |device, start, cancel| {
                send(
                    server,
                    [(true, start), (false, start + 10)].map(|(down, time)| Input::Button {
                        device,
                        code: RIGHT,
                        down,
                        time,
                        cancelled: !down && cancel,
                    }),
                );
            };
            server.input(Key(SUPER, true, u32::MAX - 1300));
            native(7, u32::MAX - 1200, false);
            native(8, u32::MAX - 1100, false);
            narrow(server, &mut app);
            native(8, u32::MAX - 1000, true);
            native(8, u32::MAX - 900, false);
            narrow(server, &mut app);
            // A second mouse can overlap the press without changing the
            // first and last holder. The next clean click starts a new pair.
            let button = |down, time| Input::Button {
                device: 8,
                code: RIGHT,
                down,
                time,
                cancelled: false,
            };
            send(
                server,
                [
                    button(true, u32::MAX - 800),
                    Input::ButtonShared { code: RIGHT },
                    button(false, u32::MAX - 790),
                ],
            );
            narrow(server, &mut app);
            native(8, u32::MAX - 700, false);
            narrow(server, &mut app);
            send(server, [Input::DeviceLost { device: 8 }]);
            native(8, u32::MAX - 600, false);
            narrow(server, &mut app);
            // Exactly 400 ms between presses, across the event clock rollover.
            native(8, u32::MAX - 199, false);
            native(8, 200, false);
            server.input(Key(SUPER, false, 211));
            present([(&mut app, RED, 640, 480)]);
            server.call(|s| assert_eq!(pixel(s, 0, 639, 160), RED));
        },
    );
}
