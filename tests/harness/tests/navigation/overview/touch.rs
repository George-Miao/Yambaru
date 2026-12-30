use yambaru_wayland::native::Touch;
use yambaru_wayland::{Session, WorkspaceMode, WorkspaceStatus};

use super::{Client, ENTER, ESC, Event, Input, Key, Motion, Surface, pinch};
use crate::{BLUE, GREEN, Pages, RED, Server, pixel, reset, run, send, status, window};

const DEVICE: u64 = 17;

fn open(server: &Server, clients: &mut [&mut Client]) {
    server.call(|s| s.set_touch_capability(true));
    for app in clients {
        app.expect(Event::TouchCapability(true));
        // Dispatching the capability sends the client's get_touch request.
        reset(app);
    }
    server.input(Motion(742., 168., 1));
    pinch(server, 2);
}

fn quiet(clients: &mut [&mut Client]) {
    for app in clients {
        app.sync();
        assert!(
            !app.pending.iter().any(|e| matches!(
                e,
                Event::TouchDown { .. }
                    | Event::TouchMotion { .. }
                    | Event::TouchUp { .. }
                    | Event::TouchCancel
                    | Event::TouchFrame
                    | Event::Button { .. }
            )),
            "{} received overview input: {:?}",
            app.name,
            app.pending
        );
    }
}

fn touch<const N: usize>(phases: [Touch; N]) -> impl FnOnce(&mut Session) {
    move |s| {
        for phase in phases {
            s.workspace_touch(DEVICE, Some("Yambaru-1"), phase);
        }
        s.workspace_touch(DEVICE, Some("Yambaru-1"), Touch::Frame);
    }
}

// Use local logical coordinates on the 960x720 panel at 150%.
fn down(slot: u32, time: u32, x: f64, y: f64) -> Touch {
    Touch::Down {
        slot,
        time,
        position: (x / 640., y / 480.),
    }
}

fn motion(slot: u32, time: u32, x: f64, y: f64) -> Touch {
    Touch::Motion {
        slot,
        time,
        position: (x / 640., y / 480.),
    }
}

fn up(slot: u32, time: u32) -> Touch {
    Touch::Up { slot, time }
}

fn selected(server: &Server, pages: &Pages, number: u32, time: u32) {
    // Force a presentation outside the cards even when the last input was
    // supposed to have no effect. A queued activation must not pass unnoticed.
    server.refresh(move |s| s.input(Motion(742., 168. + f64::from(time), time)));
    assert_eq!(
        status(server, 1),
        WorkspaceStatus {
            mode: WorkspaceMode::Overview,
            overview_number: Some(number),
            ..pages.start
        }
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn tap_activates_the_pressed_card_only_on_lift() {
    run(
        "overview::touch::tap_activates_the_pressed_card_only_on_lift",
        |runtime, server| {
            let mut pages = Pages::new(runtime, server, 1);
            open(server, &mut [&mut pages.red, &mut pages.green]);
            server.call(|s| assert_eq!(pixel(s, 1, 390, 600), GREEN));
            server.call(touch([down(0, 5, 260., 400.)]));
            server.call(touch([motion(0, 6, 268., 400.)]));
            selected(server, &pages, 1, 7);
            pages.passive();

            server.refresh(touch([up(0, 8)]));
            assert_eq!(status(server, 1), pages.switched());
            server.call(|s| assert_eq!(pixel(s, 1, 150, 300), GREEN));
            pages.red.expect(Event::KeyboardFocus(false));
            pages.green.expect(Event::KeyboardFocus(true));
            quiet(&mut [&mut pages.red, &mut pages.green]);

            // Only a fresh contact on the now visible workspace is client
            // input.
            server.call(touch([down(0, 9, 260., 400.)]));
            pages.green.take("fresh touch", |e| {
                matches!(
                    e,
                    Event::TouchDown {
                        time: 9,
                        surface: Surface::Toplevel,
                        ..
                    }
                )
            });
            pages.green.expect(Event::TouchFrame);
            server.call(touch([up(0, 10)]));
            pages.green.take("fresh lift", |e| {
                matches!(e, Event::TouchUp { time: 10, .. })
            });
            pages.green.expect(Event::TouchFrame);
            quiet(&mut [&mut pages.red, &mut pages.green]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn centroid_steps_both_ways_without_confirming() {
    run(
        "overview::touch::centroid_steps_both_ways_without_confirming",
        |runtime, server| {
            let mut pages = Pages::new(runtime, server, 1);
            open(server, &mut [&mut pages.red, &mut pages.green]);
            server.call(touch([down(0, 5, 260., 288.), down(3, 6, 300., 240.)]));
            // A spread in one report starts against the upper boundary.
            // Processing one slot at a time would discard half the motion.
            server.call(touch([motion(0, 6, 260., 408.), motion(3, 6, 300., 120.)]));
            selected(server, &pages, 1, 6);
            server.call(touch([motion(0, 6, 260., 288.), motion(3, 6, 300., 240.)]));
            // Moving just one finger 72 logical pixels moves the centroid 36.
            server.call(touch([motion(0, 7, 260., 216.)]));
            selected(server, &pages, 1, 8);
            server.call(touch([motion(3, 9, 300., 216.)]));
            selected(server, &pages, 2, 10);
            server.call(|s| assert_eq!(pixel(s, 1, 390, 360), GREEN));
            server.call(touch([
                motion(0, 11, 260., 264.),
                motion(3, 12, 300., 264.),
            ]));
            selected(server, &pages, 1, 13);
            server.call(touch([up(3, 14)]));
            server.call(touch([up(0, 15)]));
            selected(server, &pages, 1, 16);
            pages.passive();
            quiet(&mut [&mut pages.red, &mut pages.green]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn cancelled_contacts_cannot_resume_or_confirm() {
    run(
        "overview::touch::cancelled_contacts_cannot_resume_or_confirm",
        |runtime, server| {
            let mut pages = Pages::new(runtime, server, 1);
            open(server, &mut [&mut pages.red, &mut pages.green]);
            server.call(touch([down(0, 5, 260., 400.)]));
            server.call(touch([Touch::Cancel]));
            server.call(touch([up(0, 6)]));
            selected(server, &pages, 1, 7);

            // Returning to two fingers must not restart a cancelled browse.
            server.call(touch([down(0, 8, 260., 288.), down(1, 9, 300., 288.)]));
            server.call(touch([down(2, 10, 340., 288.)]));
            server.call(touch([up(2, 11)]));
            server.call(touch([
                motion(0, 12, 260., 240.),
                motion(1, 13, 300., 240.),
            ]));
            server.call(touch([up(1, 14), up(0, 15)]));
            selected(server, &pages, 1, 16);

            // The two sessions show identical numbered cards, but the old
            // press has no claim on the new presentation.
            server.call(touch([down(0, 17, 260., 400.)]));
            server.refresh(|s| s.input(Key(ESC, true, 18)));
            server.input(Key(ESC, false, 19));
            assert_eq!(status(server, 1), pages.start);
            // A second finger during the idle interval is part of the
            // cancelled gesture, not an independent client sequence.
            server.call(touch([down(1, 19, 260., 240.), up(1, 19)]));
            quiet(&mut [&mut pages.red, &mut pages.green]);
            pinch(server, 20);
            server.call(touch([up(0, 23)]));
            selected(server, &pages, 1, 24);

            server.call(touch([down(0, 25, 260., 400.)]));
            send(server, [Input::DeviceLost { device: DEVICE }]);
            server.call(touch([up(0, 26)]));
            selected(server, &pages, 1, 27);
            pages.passive();

            // Reusing the retired slot must start a fresh, usable sequence.
            server.call(touch([down(0, 28, 260., 400.)]));
            server.refresh(touch([up(0, 29)]));
            assert_eq!(status(server, 1), pages.switched());
            quiet(&mut [&mut pages.red, &mut pages.green]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn unmapped_second_panel_keeps_a_dismissed_sequence_consumed() {
    run(
        "overview::touch::unmapped_second_panel_keeps_a_dismissed_sequence_consumed",
        |runtime, server| {
            let mut pages = Pages::new(runtime, server, 1);
            open(server, &mut [&mut pages.red, &mut pages.green]);
            server.call(touch([down(0, 5, 260., 400.)]));
            server.call(|s| {
                s.workspace_touch(18, Some("missing"), down(2, 6, 260., 240.));
                s.workspace_touch(18, Some("missing"), Touch::Frame);
            });
            server.refresh(|s| s.input(Key(ESC, true, 7)));
            server.input(Key(ESC, false, 8));
            server.call(touch([up(0, 9)]));
            server.call(touch([down(1, 10, 260., 240.), up(1, 11)]));
            quiet(&mut [&mut pages.red, &mut pages.green]);
            server.call(|s| s.workspace_touch(18, Some("missing"), up(2, 12)));
            server.call(touch([down(0, 13, 260., 240.)]));
            pages.red.take("fresh contact", |e| {
                matches!(e, Event::TouchDown { time: 13, .. })
            });
            server.call(touch([up(0, 14)]));
            pages.red.take("fresh lift", |e| {
                matches!(e, Event::TouchUp { time: 14, .. })
            });
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn drag_reorders_only_within_the_pressed_card() {
    run(
        "overview::touch::drag_reorders_only_within_the_pressed_card",
        |runtime, server| {
            let mut pages = Pages::new(runtime, server, 1);
            let mut blue = window(runtime, server, 1, "Right", BLUE);
            open(server, &mut [&mut pages.red, &mut blue, &mut pages.green]);
            let cards = || {
                server.call(|s| {
                    assert_eq!(pixel(s, 1, 390, 600), GREEN);
                    [390, 600].map(|x| pixel(s, 1, x, 360))
                })
            };
            assert_eq!(cards(), [RED, BLUE]);
            server.call(touch([down(0, 5, 260., 240.)]));
            server.call(touch([motion(0, 6, 260., 400.)]));
            server.call(touch([up(0, 7)]));
            selected(server, &pages, 1, 8);
            assert_eq!(cards(), [RED, BLUE]);

            // The rightmost quarter of the blue tile inserts a column after it.
            // Even a valid drop target cannot survive a cancelled drag.
            for (time, cancel) in [(9, true), (14, false)] {
                server.call(touch([down(0, time, 260., 240.)]));
                server.call(touch([motion(0, time + 1, 400., 240.)]));
                selected(server, &pages, 1, time + 2);
                assert_eq!(cards(), [RED, BLUE]);
                if cancel {
                    server.call(touch([Touch::Cancel]));
                }
                server.call(touch([up(0, time + 3)]));
                selected(server, &pages, 1, time + 4);
            }
            assert_eq!(cards(), [BLUE, RED]);
            server.refresh(|s| s.input(Key(ENTER, true, 19)));
            server.input(Key(ENTER, false, 20));
            assert_eq!(status(server, 1), pages.start);
            server.call(|s| assert_eq!([240, 720].map(|x| pixel(s, 1, x, 300)), [BLUE, RED]));
            quiet(&mut [&mut pages.red, &mut blue, &mut pages.green]);
        },
    );
}
