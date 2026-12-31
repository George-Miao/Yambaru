use yambaru::TestInput;
use yambaru_harness::{ClientEvent as Event, Surface};
use yambaru_wayland::native::{Event as Input, Touch};

use super::keyboard::actions::desktop;
use super::keyboard::{magnify, secondary_pair};
use super::{Client, GREEN, RED, Server, attach, pixel, reset, run, send, window};

const DEVICE: u64 = 7;
const PRIMARY: Option<&str> = Some("Yambaru-0");
const SCALED: Option<&str> = Some("Yambaru-1");

fn capability(server: &Server, present: bool, clients: &mut [&mut Client]) {
    server.call(move |s| s.set_touch_capability(present));
    for app in clients {
        app.expect(Event::TouchCapability(present));
        // Binding or releasing wl_touch is itself a request from dispatch.
        app.sync();
    }
}

fn frame<const N: usize>(server: &Server, output: Option<&'static str>, contacts: [Touch; N]) {
    server.call(move |s| {
        for phase in contacts {
            s.workspace_touch(DEVICE, output, phase);
        }
        s.workspace_touch(DEVICE, output, Touch::Frame);
    });
}

fn press(slot: u32, time: u32, position: (f64, f64)) -> Touch {
    Touch::Down {
        slot,
        time,
        position,
    }
}

fn touches(app: &mut Client) -> impl Iterator<Item = Event> + '_ {
    app.sync();
    app.pending.extract_if(.., |event| {
        matches!(
            event,
            Event::TouchDown { .. }
                | Event::TouchMotion { .. }
                | Event::TouchUp { .. }
                | Event::TouchFrame
                | Event::TouchCancel
        )
    })
}

// Each frame below has one update per receiving client. In particular the
// final up must still be followed by a frame even with no contacts left.
fn update(app: &mut Client) -> Event {
    let mut events = touches(app);
    let event = events.next().expect("missing touch update");
    assert_eq!(events.next(), Some(Event::TouchFrame));
    assert_eq!(events.next(), None);
    event
}

fn position((x, y): (f64, f64), expected: (f64, f64)) {
    // wl_fixed_t has eight fractional bits.
    assert!(
        (x - expected.0).abs() <= 1. / 256.,
        "x: {x} vs {expected:?}"
    );
    assert!(
        (y - expected.1).abs() <= 1. / 256.,
        "y: {y} vs {expected:?}"
    );
}

fn down(app: &mut Client, stamp: u32, target: Surface, local: (f64, f64)) -> i32 {
    let Event::TouchDown {
        time,
        surface,
        id,
        x,
        y,
        ..
    } = update(app)
    else {
        panic!("expected a touch down on {}", app.name);
    };
    assert_eq!((time, surface), (stamp, target));
    position((x, y), local);
    id
}

fn motion(app: &mut Client, stamp: u32, contact: i32, local: (f64, f64)) {
    let Event::TouchMotion { time, id, x, y } = update(app) else {
        panic!("expected touch motion on {}", app.name);
    };
    assert_eq!((time, id), (stamp, contact));
    position((x, y), local);
}

fn up(app: &mut Client, stamp: u32, contact: i32) {
    let Event::TouchUp { time, id, .. } = update(app) else {
        panic!("expected a touch up on {}", app.name);
    };
    assert_eq!((time, id), (stamp, contact));
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn crossing_contacts_keep_their_clients() {
    run(
        "touch::crossing_contacts_keep_their_clients",
        |runtime, server| {
            let mut left = window(runtime, server, 1, "Left", RED);
            let mut right = window(runtime, server, 1, "Right", GREEN);
            capability(server, true, &mut [&mut left, &mut right]);
            server.input(TestInput::Motion(1080., 200., 1));
            right.expect(Event::PointerEnter { x: 120., y: 200. });
            reset(&mut left);
            reset(&mut right);
            assert_eq!(left.client.keyboard_focus(), None);

            // The 960x720 panel shows two 320x480 logical columns at 150%.
            frame(server, SCALED, [press(0, 2, (0.251, 0.625))]);
            let a = down(&mut left, 2, Surface::Toplevel, (160.64, 300.));
            left.expect(Event::KeyboardFocus(true));
            assert_eq!(touches(&mut right).next(), None);

            frame(
                server,
                SCALED,
                [
                    press(3, 3, (0.875, 0.25)),
                    Touch::Motion {
                        slot: 0,
                        time: 4,
                        position: (0.75, 0.5),
                    },
                ],
            );
            let b = down(&mut right, 3, Surface::Toplevel, (240., 120.));
            assert_ne!(a, b);
            motion(&mut left, 4, a, (480., 240.));
            // A reload maps future downs to the other monitor, not either
            // existing contact or its final release.
            frame(
                server,
                PRIMARY,
                [
                    Touch::Motion {
                        slot: 3,
                        time: 5,
                        position: (0.125, 0.75),
                    },
                    Touch::Up { slot: 0, time: 6 },
                ],
            );
            motion(&mut right, 5, b, (-240., 360.));
            up(&mut left, 6, a);
            frame(server, PRIMARY, [Touch::Up { slot: 3, time: 7 }]);
            up(&mut right, 7, b);

            for app in [&mut left, &mut right] {
                assert_eq!(touches(app).next(), None);
                assert!(
                    !app.pending.iter().any(|event| matches!(
                        event,
                        Event::Button { .. }
                            | Event::PointerFocus(_)
                            | Event::PointerEnter { .. }
                            | Event::Motion { .. }
                            | Event::Relative { .. }
                    )),
                    "pointer emulation on {}: {:?}",
                    app.name,
                    app.pending
                );
            }
            // A relative step also catches a warp that emitted no pointer
            // event.
            server.input(TestInput::Relative(2., -1., 8_000));
            right.expect(Event::Motion { x: 122., y: 199. });
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn zoom_moves_to_the_rotated_panel_only_on_presentation() {
    desktop(
        "touch::zoom_moves_to_the_rotated_panel_only_on_presentation",
        |runtime, server| {
            let _primary = window(runtime, server, 0, "Primary", RED);
            let [mut left, mut right] = secondary_pair(runtime, server, [RED, GREEN]);
            capability(server, true, &mut [&mut left, &mut right]);
            server.call(|s| {
                s.workspace_rotate_180(1);
                s.input(TestInput::Motion(240., 120., 1));
            });
            magnify(server, 2);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 399, 300), RED);
                assert_ne!(pixel(s, 0, 400, 300), RED);
                assert_eq!(pixel(s, 1, 479, 450), RED);
                assert_eq!(pixel(s, 1, 480, 450), GREEN);
            });

            // Raw (416.25, 270) rotates to (543.75, 450). The cursor has
            // crossed displays, but this down still sees the unmagnified pair.
            let position = (111. / 256., 0.375);
            server.refresh(move |s| {
                s.input(TestInput::Motion(880., 120., 4));
                s.workspace_touch(DEVICE, SCALED, press(0, 5, position));
                s.workspace_touch(DEVICE, SCALED, Touch::Frame);
            });
            let id = down(&mut right, 5, Surface::Toplevel, (42.5, 300.));
            server.call(|s| {
                assert_eq!(pixel(s, 0, 319, 300), RED);
                assert_ne!(pixel(s, 0, 320, 300), RED);
                assert_eq!(pixel(s, 1, 599, 450), RED);
                assert_eq!(pixel(s, 1, 600, 450), GREEN);
            });

            // Pan (360, 180) at 2x now puts that sample at (301.25, 210)
            // logically. Motion stays with the first client; a new down
            // at the same sensor position must hit the other side.
            frame(
                server,
                SCALED,
                [Touch::Motion {
                    slot: 0,
                    time: 6,
                    position,
                }],
            );
            motion(&mut right, 6, id, (-18.75, 210.));
            frame(server, SCALED, [Touch::Up { slot: 0, time: 7 }]);
            up(&mut right, 7, id);
            frame(server, SCALED, [press(0, 8, position)]);
            let next = down(&mut left, 8, Surface::Toplevel, (301.25, 210.));
            frame(server, SCALED, [Touch::Up { slot: 0, time: 9 }]);
            up(&mut left, 9, next);
            assert_eq!(touches(&mut right).next(), None);
        },
    );
}

fn stale(server: &Server, output: Option<&'static str>) {
    frame(
        server,
        output,
        [Touch::Motion {
            slot: 0,
            time: 12,
            position: (0.25, 0.5),
        }],
    );
    frame(server, output, [Touch::Up { slot: 0, time: 13 }]);
}

fn fresh(server: &Server, output: Option<&'static str>, app: &mut Client) {
    frame(server, output, [press(0, 14, (0.25, 0.5))]);
    let id = down(app, 14, Surface::Toplevel, (160., 240.));
    frame(server, output, [Touch::Up { slot: 0, time: 15 }]);
    up(app, 15, id);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn output_loss_never_redirects_a_contact() {
    run(
        "touch::output_loss_never_redirects_a_contact",
        |runtime, server| {
            let mut survivor = window(runtime, server, 0, "Survivor", RED);
            let mut target = window(runtime, server, 1, "Target", GREEN);
            capability(server, true, &mut [&mut survivor, &mut target]);
            for output in [None, Some("unknown")] {
                frame(server, output, [press(0, 1, (0.25, 0.5))]);
                frame(server, output, [Touch::Up { slot: 0, time: 2 }]);
            }
            for app in [&mut survivor, &mut target] {
                assert_eq!(touches(app).next(), None);
            }

            frame(server, SCALED, [press(0, 10, (0.25, 0.5))]);
            down(&mut target, 10, Surface::Toplevel, (160., 240.));
            server.refresh(|s| s.input(TestInput::RemoveOutput(1)));
            target.expect(Event::TouchCancel);
            stale(server, SCALED);
            // Even with a single head left an explicit, disconnected
            // destination cannot be replaced by automatic selection.
            frame(server, SCALED, [press(0, 13, (0.25, 0.5))]);
            frame(server, SCALED, [Touch::Up { slot: 0, time: 13 }]);
            for app in [&mut survivor, &mut target] {
                assert_eq!(touches(app).next(), None);
            }
            fresh(server, None, &mut survivor);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn device_loss_cancels_every_participant() {
    run(
        "touch::device_loss_cancels_every_participant",
        |runtime, server| {
            server.call(|s| s.set_touch_capability(true));
            let mut left = window(runtime, server, 0, "Left", RED);
            let mut right = window(runtime, server, 0, "Right", GREEN);
            for app in [&mut left, &mut right] {
                app.expect(Event::TouchCapability(true));
                app.sync();
            }
            frame(
                server,
                PRIMARY,
                [press(0, 10, (0.25, 0.5)), press(1, 11, (0.75, 0.5))],
            );
            down(&mut left, 10, Surface::Toplevel, (160., 240.));
            down(&mut right, 11, Surface::Toplevel, (160., 240.));
            send(server, [Input::DeviceLost { device: DEVICE }]);
            for app in [&mut left, &mut right] {
                app.expect(Event::TouchCancel);
            }
            stale(server, PRIMARY);
            frame(server, PRIMARY, [Touch::Up { slot: 1, time: 13 }]);
            for app in [&mut left, &mut right] {
                assert_eq!(touches(app).next(), None);
            }
            capability(server, false, &mut [&mut left, &mut right]);
            capability(server, true, &mut [&mut left, &mut right]);
            fresh(server, PRIMARY, &mut left);
            assert_eq!(touches(&mut right).next(), None);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn dismissed_popup_does_not_hand_off_to_parent() {
    run(
        "touch::dismissed_popup_does_not_hand_off_to_parent",
        |runtime, server| {
            let mut app = window(runtime, server, 0, "Parent", RED);
            capability(server, true, &mut [&mut app]);
            let (a, b, popup) = app.client.show_children().unwrap();
            app.expect(Event::Frame(popup));
            attach(&mut app, 320, RED);
            app.expect(Event::Frame(a));
            app.expect(Event::Frame(b));

            frame(server, PRIMARY, [press(0, 10, (81. / 640., 81. / 480.))]);
            down(&mut app, 10, Surface::Popup, (16., 12.));
            app.client.dismiss_popup().unwrap();
            app.expect(Event::TouchCancel);
            stale(server, PRIMARY);
            assert_eq!(touches(&mut app).next(), None);

            frame(server, PRIMARY, [press(0, 14, (25. / 640., 25. / 480.))]);
            let id = down(&mut app, 14, Surface::ChildA, (25., 25.));
            frame(server, PRIMARY, [Touch::Up { slot: 0, time: 15 }]);
            up(&mut app, 15, id);
        },
    );
}
