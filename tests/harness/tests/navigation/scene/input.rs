use std::time::Duration;

use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::Lifetime;
use yambaru::TestInput::{Button, Key, Motion};
use yambaru_core::layout::Mode;
use yambaru_harness::{ClientEvent as Event, Surface};
use yambaru_wayland::{SceneProfile, Style, Timing};

use super::{accept, advance, owner, rect, scene};
use crate::{BTN_LEFT, Client, GREEN, RED, Server, head, pixel, reset, run, window};

fn profile(timing: Timing) -> SceneProfile {
    SceneProfile {
        timing,
        style: Style {
            radius: 32,
            ..Style::default()
        },
    }
}

fn no_buttons(app: &mut Client) {
    app.sync();
    assert!(
        !app.pending
            .iter()
            .any(|e| matches!(e, Event::Button { .. })),
        "{} received unexpected button input: {:?}",
        app.name,
        app.pending
    );
}

fn click(server: &Server, app: &mut Client, time: u32) {
    server.input(Button(BTN_LEFT, true, time));
    server.input(Button(BTN_LEFT, false, time + 1));
    app.left_button(true, time);
    app.left_button(false, time + 1);
    no_buttons(app);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn rounded_background_owns_both_edges() {
    run(
        "scene::input::rounded_background_owns_both_edges",
        |runtime, server| {
            scene(server, profile(Timing::REDUCED));
            for (output, origin) in [(0, 0.), (1, 640.)] {
                let mut app = window(runtime, server, output, "Rounded", RED);
                server.input(Motion(origin + 400., 200., 1));
                reset(&mut app);
                server.input(Motion(origin + 3., 3., 2));
                server.input(Button(BTN_LEFT, true, 3));
                no_buttons(&mut app);
                assert!(
                    !app.pending
                        .iter()
                        .any(|e| matches!(e, Event::PointerEnter { .. }))
                );

                // Crossing into the body before release must not grant a
                // serial.
                server.input(Motion(origin + 160., 200., 4));
                server.input(Button(BTN_LEFT, false, 5));
                app.expect(Event::PointerEnter { x: 160., y: 200. });
                no_buttons(&mut app);
                click(server, &mut app, 6);
                app.client.close().unwrap();
            }
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn held_click_tracks_only_shown_motion() {
    run(
        "scene::input::held_click_tracks_only_shown_motion",
        |runtime, server| {
            scene(server, profile(Timing::new(0, 200, 0, 0, 0).unwrap()));
            let mut app = window(runtime, server, 1, "Captured", GREEN);
            server.input(Motion(800., 200., 1));
            app.expect(Event::PointerEnter { x: 160., y: 200. });
            server.input(Button(BTN_LEFT, true, 2));
            app.left_button(true, 2);
            reset(&mut app);
            server.refresh(|s| {
                s.workspace_float(owner(s, 1), Some(rect(240, 0, 320, 480)))
                    .unwrap();
            });

            // Inside this dispatch the clock is ahead of the last receipt. The
            // same physical pointer then moves in surface space on each flip.
            server.refresh(|s| {
                s.workspace_time(Duration::from_millis(100)).unwrap();
                s.input(Motion(802., 200., 3));
            });
            advance(server, 200);
            app.sync();
            let motion = app.pending.iter().filter_map(|e| match e {
                Event::Motion { x, y } => Some((*x, *y)),
                _ => None,
            });
            assert!(
                motion.eq([(162., 200.), (42., 200.), (-78., 200.)]),
                "{:?}",
                app.pending
            );
            assert!(!app.pending.contains(&Event::PointerFocus(None)));
            server.input(Button(BTN_LEFT, false, 4));
            app.left_button(false, 4);
            app.expect(Event::PointerFocus(None));
            server.input(Motion(960., 200., 5));
            app.expect(Event::PointerEnter { x: 80., y: 200. });
            click(server, &mut app, 6);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn menu_outside_rounded_parent() {
    run(
        "scene::input::menu_outside_rounded_parent",
        |runtime, server| {
            scene(server, profile(Timing::REDUCED));
            let mut app = window(runtime, server, 1, "Menu owner", GREEN);
            server.call(|s| {
                s.workspace_float(owner(s, 1), Some(rect(50, 100, 88, 120)))
                    .unwrap();
            });
            accept(&mut app, 88, 120, GREEN);
            let (_, _, menu) = app.client.show_children().unwrap();
            app.expect(Event::Frame(menu));
            reset(&mut app);

            // The menu starts at (65,69) relative to the 88-wide parent. The
            // sample is outside the parent but inside the independent XDG role.
            server.input(Motion(780., 180., 1));
            app.expect(Event::PointerFocus(Some(Surface::Popup)));
            app.expect(Event::PointerEnter { x: 25., y: 11. });
            click(server, &mut app, 2);
            app.client.dismiss_popup().unwrap();
            app.sync();
            server.input(Button(BTN_LEFT, true, 4));
            server.input(Motion(740., 160., 5));
            server.input(Button(BTN_LEFT, false, 6));
            app.expect(Event::PointerFocus(Some(Surface::Toplevel)));
            no_buttons(&mut app);
            click(server, &mut app, 7);
        },
    );
}

fn indicate(server: &Server, time: u32) {
    server.refresh(move |s| {
        s.input(Motion(160., 240., time));
        s.input(Key(125, true, time + 1));
        s.input(Button(BTN_LEFT, true, time + 2));
    });
    server.input(Key(125, false, time + 3));
    server.refresh(move |s| s.input(Motion(850., 310., time + 4)));
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn stationary_drop_rejects_changed_guide() {
    run(
        "scene::input::stationary_drop_rejects_changed_guide",
        |runtime, server| {
            scene(server, profile(Timing::new(0, 0, 200, 0, 0).unwrap()));
            let mut source = window(runtime, server, 0, "Source", RED);
            let mut anchor = window(runtime, server, 1, "Anchor", GREEN);
            let (from, to) = server.call(|s| {
                let to = head(s, 1).1;
                s.workspace_layout(to, Mode::Master).unwrap();
                (owner(s, 0), to)
            });
            accept(&mut anchor, 640, 480, GREEN);
            indicate(server, 1);
            const GUIDE: [u8; 3] = [0x4c, 0xe6, 0xc2];
            server.call(|s| {
                // The accepted insertion edge is still only 320 logical units
                // wide even though the client has committed its final buffer.
                assert_eq!(pixel(s, 1, 180, 719), GUIDE);
                assert_ne!(pixel(s, 1, 720, 719), GUIDE);
            });
            advance(server, 200);
            server.refresh(|s| s.input(Button(BTN_LEFT, false, 6)));
            server.call(move |s| {
                assert_eq!(owner(s, 0), from);
                let control = s.workspace_scene().unwrap().control();
                assert_eq!(control.owner(from.window).unwrap().output, head(s, 0).0);
            });
            no_buttons(&mut source);
            no_buttons(&mut anchor);

            // A new gesture to the same point sees the wider insertion edge.
            indicate(server, 7);
            server.call(|s| assert_eq!(pixel(s, 1, 720, 719), GUIDE));
            server.refresh(|s| s.input(Button(BTN_LEFT, false, 12)));
            source.expect(Event::PreferredScale(180));
            server.call(move |s| {
                let scene = s.workspace_scene().unwrap();
                assert_eq!(scene.desktop().home(from.window), Some(to));
                assert_eq!(
                    scene.control().owner(from.window).unwrap().output,
                    head(s, 1).0
                );
            });
            no_buttons(&mut source);
            no_buttons(&mut anchor);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn confinement_stops_on_the_painted_round_corner() {
    run(
        "scene::input::confinement_stops_on_the_painted_round_corner",
        |runtime, server| {
            scene(server, profile(Timing::REDUCED));
            let mut app = window(runtime, server, 0, "Rounded", RED);
            server.input(Motion(16., 64., 1));
            reset(&mut app);
            let _confinement = app
                .client
                .confine_pointer(Lifetime::Persistent, None)
                .unwrap();
            app.expect(Event::Confined(true));
            server.input(Motion(16., -20., 2));
            let Event::Motion { x, y } = app.take("corner contact", |event| {
                matches!(event, Event::Motion { .. })
            }) else {
                unreachable!()
            };
            assert_eq!(x, 16.);
            let edge = 32. - (32_f64.powi(2) - 16_f64.powi(2)).sqrt();
            assert!(
                (edge..=edge + 1. / 256.).contains(&y),
                "wrong corner contact: {y}"
            );
            server.input(Motion(25., 85., 3));
            app.expect(Event::Motion { x: 25., y: 85. });
            app.sync();
            assert!(
                !app.pending
                    .iter()
                    .any(|e| matches!(e, Event::PointerFocus(None) | Event::Confined(false)))
            );
        },
    );
}
