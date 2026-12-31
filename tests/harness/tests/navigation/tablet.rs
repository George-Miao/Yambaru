use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_tool_v2::{Capability, Type};
use yambaru::TestInput::{Button, Key, Motion, Relative, RemoveOutput};
use yambaru_core::Placement;
use yambaru_core::control::{Grab, Transfer};
use yambaru_harness::{ClientEvent as Event, Surface, TabletEvent as T};
use yambaru_wayland::native::{Event as Input, Tablet, TabletInfo, TabletTarget, Tip, Tool};

use super::{BTN_LEFT, Client, GREEN, RED, Server, head, pixel, reset, run, send, window};

mod zoom;

const BARREL: u32 = 0x14b;
const LEFT: (f64, f64) = (0.125, 0.375);
const RIGHT: (f64, f64) = (0.875, 0.25);

fn fixed(head: usize) -> TabletTarget {
    TabletTarget::Output(format!("Yambaru-{head}"))
}

fn pen(phase: Tip, time: u32, position: (f64, f64), pressure: f64) -> Tablet {
    Tablet {
        tool: Tool::Pen,
        phase,
        position,
        time,
        pressure: Some(pressure),
        distance: None,
        tilt: None,
        rotation: None,
        slider: None,
        wheel: None,
    }
}

fn report(server: &Server, device: u64, target: Option<TabletTarget>, sample: Tablet) {
    server.call(move |s| {
        let info = TabletInfo {
            name: "Drawing pad",
            target: target.as_ref(),
        };
        s.workspace_tablet(device, info, sample);
    });
}

fn events(app: &mut Client) -> Vec<T> {
    app.sync();
    app.pending
        .extract_if(.., |e| matches!(e, Event::Tablet(_)))
        .map(|event| {
            let Event::Tablet(event) = event else {
                unreachable!()
            };
            event
        })
        .collect()
}

// Device descriptions are seat-wide; input, including frame, is not.
fn description(event: &T) -> bool {
    matches!(
        event,
        T::TabletAdded | T::TabletReady | T::ToolAdded | T::Type(_) | T::Capability(_) | T::Ready
    )
}

fn quiet(app: &mut Client) {
    let events = events(app);
    assert!(
        events.iter().all(description),
        "input on {}: {events:?}",
        app.name
    );
}

fn frame(app: &mut Client, time: u32) -> Vec<T> {
    let mut events = events(app);
    assert_eq!(
        events.pop(),
        Some(T::Frame(time)),
        "{}: {events:?}",
        app.name
    );
    assert!(
        !events.iter().any(|e| matches!(e, T::Frame(_))),
        "{events:?}"
    );
    events
}

fn motion(events: &[T], x: f64, y: f64, pressure: u32) {
    // Use exactly representable wl_fixed coordinates. Do not accept a replay
    // of the previous client's position or pressure before the current values.
    let positions = events.iter().filter(|e| matches!(e, T::Motion { .. }));
    let pressures = events.iter().filter(|e| matches!(e, T::Pressure(_)));
    assert!(positions.eq([&T::Motion { x, y }]), "{events:?}");
    assert!(pressures.eq([&T::Pressure(pressure)]), "{events:?}");
}

fn enter(events: &[T], x: f64, y: f64, pressure: u32) -> u32 {
    let Some(T::In {
        serial,
        surface: Surface::Toplevel,
    }) = events.iter().find(|e| !description(e))
    else {
        panic!("expected proximity on the root: {events:?}");
    };
    motion(events, x, y, pressure);
    *serial
}

fn down(app: &mut Client, time: u32) {
    let events = frame(app, time);
    assert!(events.iter().any(|e| matches!(e, T::Down(_))), "{events:?}");
}

fn barrel(down: bool) -> Tip {
    Tip::Button { code: BARREL, down }
}

fn button(app: &mut Client, time: u32, pressed: bool) {
    let events = frame(app, time);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, T::Button { code: BARREL, down, .. } if *down == pressed)),
        "{events:?}"
    );
}

fn cancelled(app: &mut Client) {
    let events = events(app);
    assert!(
        matches!(events.as_slice(), [T::Up, T::Out, T::Frame(_)]),
        "{events:?}"
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn hover_crosses_but_tip_and_barrel_hold_the_surface() {
    run(
        "tablet::hover_crosses_but_tip_and_barrel_hold_the_surface",
        |runtime, server| {
            server.call(|s| s.set_touch_capability(true));
            let mut left = window(runtime, server, 1, "Left", RED);
            let mut right = window(runtime, server, 1, "Right", GREEN);
            server.input(Motion(1080., 200., 1));
            right.expect(Event::PointerEnter { x: 120., y: 200. });
            for app in [&mut left, &mut right] {
                app.expect(Event::TouchCapability(true));
                reset(app);
            }
            let draw = |sample| report(server, 7, Some(fixed(1)), sample);
            // Two 320x480 columns on the 960x720 panel at 150%.
            draw(pen(Tip::In, 2, (65. / 256., 0.625), 0.));
            enter(&frame(&mut left, 2), 162.5, 300., 0);
            quiet(&mut right);
            assert_eq!(left.client.keyboard_focus(), None);
            assert_eq!(right.client.keyboard_focus(), Some(Surface::Toplevel));
            draw(pen(Tip::Motion, 3, RIGHT, 1. / 3.));
            assert_eq!(frame(&mut left, 3), [T::Out]);
            enter(&frame(&mut right, 3), 240., 120., 21845);

            draw(pen(Tip::Down, 4, RIGHT, 2. / 3.));
            down(&mut right, 4);
            draw(pen(Tip::Motion, 5, LEFT, 1.));
            motion(&frame(&mut right, 5), -240., 180., 65535);
            draw(pen(Tip::Up, 6, RIGHT, 0.));
            assert!(frame(&mut right, 6).contains(&T::Up));
            draw(pen(barrel(true), 7, RIGHT, 0.));
            button(&mut right, 7, true);
            draw(pen(Tip::Motion, 8, LEFT, 2. / 3.));
            motion(&frame(&mut right, 8), -240., 180., 43690);
            draw(pen(barrel(false), 9, RIGHT, 0.));
            button(&mut right, 9, false);
            draw(pen(Tip::Out, 10, RIGHT, 0.));
            assert_eq!(frame(&mut right, 10), [T::Out]);
            quiet(&mut left);
            for app in [&left, &right] {
                assert!(
                    !app.pending.iter().any(|event| matches!(
                        event,
                        Event::Button { .. }
                            | Event::PointerFocus(_)
                            | Event::PointerEnter { .. }
                            | Event::Motion { .. }
                            | Event::Relative { .. }
                            | Event::TouchDown { .. }
                            | Event::TouchMotion { .. }
                            | Event::TouchUp { .. }
                            | Event::TouchCancel
                            | Event::TouchFrame
                            | Event::Key { .. }
                            | Event::AxisFrame
                    )),
                    "emulation on {}: {:?}",
                    app.name,
                    app.pending
                );
            }
            // A silent warp would change the next ordinary mouse report.
            server.input(Relative(2., -1., 11_000));
            right.expect(Event::Motion { x: 122., y: 199. });
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn axes_and_tool_lifetime_are_per_device() {
    run(
        "tablet::axes_and_tool_lifetime_are_per_device",
        |runtime, server| {
            let mut left = window(runtime, server, 0, "Left", RED);
            let mut right = window(runtime, server, 0, "Right", GREEN);
            let draw = |device, sample| report(server, device, Some(fixed(0)), sample);
            let stylus = Tablet {
                distance: Some(1.),
                tilt: Some((-12.5, 24.25)),
                rotation: Some(37.5),
                slider: Some(-1.),
                wheel: Some((0., 0)),
                ..pen(Tip::In, 1, LEFT, 0.)
            };
            draw(1, stylus);
            let first = frame(&mut left, 1);
            enter(&first, 80., 180., 0);
            let (header, axes) =
                first.split_at(first.iter().position(|e| !description(e)).unwrap());
            assert_eq!(header.last(), Some(&T::Ready));
            assert!(
                header.starts_with(&[T::TabletAdded, T::TabletReady, T::ToolAdded]),
                "{header:?}"
            );
            for event in [
                T::TabletAdded,
                T::TabletReady,
                T::ToolAdded,
                T::Type(Type::Pen.into()),
                T::Ready,
            ] {
                assert_eq!(
                    header.iter().filter(|e| **e == event).count(),
                    1,
                    "{header:?}"
                );
            }
            for axis in [
                Capability::Pressure,
                Capability::Distance,
                Capability::Tilt,
                Capability::Rotation,
                Capability::Slider,
                Capability::Wheel,
            ] {
                assert!(header.contains(&T::Capability(axis.into())), "{header:?}");
            }
            for event in [
                T::Distance(65535),
                T::Tilt { x: -12.5, y: 24.25 },
                T::Rotation(37.5),
                T::Slider(-65535),
            ] {
                assert!(axes.contains(&event), "{axes:?}");
            }
            draw(
                1,
                Tablet {
                    phase: Tip::Motion,
                    time: 2,
                    wheel: Some((-15., -1)),
                    ..stylus
                },
            );
            assert!(frame(&mut left, 2).contains(&T::Wheel {
                degrees: -15.,
                clicks: -1
            }));
            draw(
                1,
                Tablet {
                    phase: Tip::Out,
                    time: 3,
                    ..stylus
                },
            );
            assert_eq!(frame(&mut left, 3), [T::Out]);
            quiet(&mut right);

            let erase = |phase, time| {
                draw(
                    1,
                    Tablet {
                        tool: Tool::Eraser,
                        ..pen(phase, time, LEFT, 1.)
                    },
                )
            };
            erase(Tip::In, 4);
            let eraser = frame(&mut left, 4);
            enter(&eraser, 80., 180., 65535);
            assert!(!eraser.contains(&T::TabletAdded));
            assert!(eraser.contains(&T::ToolAdded));
            assert!(eraser.contains(&T::Type(Type::Eraser.into())));
            erase(Tip::Down, 5);
            down(&mut left, 5);
            erase(barrel(true), 6);
            button(&mut left, 6, true);
            quiet(&mut right);

            // Same display name and pen kind, but another source and
            // connection.
            draw(2, pen(Tip::In, 7, RIGHT, 0.));
            let peer = frame(&mut right, 7);
            assert!(peer.contains(&T::TabletAdded));
            assert!(peer.contains(&T::ToolAdded));
            enter(&peer, 240., 120., 0);
            quiet(&mut left);
            send(server, [Input::DeviceLost { device: 1 }]);
            let retired = events(&mut left);
            let [
                releases @ ..,
                T::Out,
                T::Frame(_),
                T::ToolRemoved,
                T::ToolRemoved,
                T::TabletRemoved,
            ] = retired.as_slice()
            else {
                panic!("unbalanced device loss: {retired:?}");
            };
            assert_eq!(releases.len(), 2);
            assert!(releases.contains(&T::Up));
            assert!(releases.iter().any(|e| matches!(
                e,
                T::Button {
                    code: BARREL,
                    down: false,
                    ..
                }
            )));
            assert_eq!(
                events(&mut right),
                [T::ToolRemoved, T::ToolRemoved, T::TabletRemoved]
            );
            draw(2, pen(Tip::Motion, 8, (0.625, 0.5), 1. / 3.));
            motion(&frame(&mut right, 8), 80., 240., 21845);
            quiet(&mut left);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn active_output_is_chosen_at_proximity_in() {
    run(
        "tablet::active_output_is_chosen_at_proximity_in",
        |runtime, server| {
            let mut primary = window(runtime, server, 0, "Primary", RED);
            primary.expect(Event::KeyboardFocus(true));
            let owner = server.call(|s| s.workspace_keyboard().unwrap().1.unwrap());
            let mut scaled = window(runtime, server, 1, "Scaled", GREEN);
            scaled.expect(Event::KeyboardFocus(true));
            server.input(Motion(100., 120., 1));
            reset(&mut primary);
            let draw = |sample| report(server, 7, Some(TabletTarget::ActiveOutput), sample);
            draw(pen(Tip::In, 2, LEFT, 0.));
            enter(&frame(&mut scaled, 2), 80., 180., 0);
            quiet(&mut primary);
            server
                .refresh(move |s| assert_eq!(s.workspace_focus(owner).unwrap(), Transfer::Applied));
            primary.expect(Event::KeyboardFocus(true));
            draw(pen(Tip::Motion, 5, (0.25, 0.5), 1.));
            motion(&frame(&mut scaled, 5), 160., 240., 65535);
            // Even an explicit profile edit must not redirect an existing tool.
            report(server, 7, Some(fixed(0)), pen(Tip::Motion, 6, LEFT, 0.));
            motion(&frame(&mut scaled, 6), 80., 180., 0);
            draw(pen(Tip::Out, 7, LEFT, 0.));
            assert_eq!(frame(&mut scaled, 7), [T::Out]);
            quiet(&mut primary);
            draw(pen(Tip::In, 8, LEFT, 1.));
            enter(&frame(&mut primary, 8), 80., 180., 65535);
            quiet(&mut scaled);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn rotated_panel_loss_requires_fresh_proximity() {
    run(
        "tablet::rotated_panel_loss_requires_fresh_proximity",
        |runtime, server| {
            let mut primary = window(runtime, server, 0, "Primary", RED);
            let mut scaled = window(runtime, server, 1, "Scaled", GREEN);
            server.call(|s| s.workspace_rotate_180(1));
            let draw =
                |target, phase, time, pos| report(server, 7, target, pen(phase, time, pos, 1.));
            // Two available heads cannot resolve an unmapped device.
            draw(None, Tip::In, 1, LEFT);
            draw(None, Tip::Out, 2, LEFT);
            quiet(&mut primary);
            quiet(&mut scaled);
            // Raw (720,450) rotates to (240,270), then 150% to (160,180).
            let point = (0.75, 0.625);
            draw(Some(fixed(1)), Tip::In, 3, point);
            enter(&frame(&mut scaled, 3), 160., 180., 65535);
            draw(Some(fixed(1)), Tip::Down, 4, point);
            down(&mut scaled, 4);
            server.refresh(|s| s.input(RemoveOutput(1)));
            cancelled(&mut scaled);
            draw(None, Tip::Motion, 5, LEFT);
            draw(None, Tip::Up, 6, LEFT);
            draw(None, Tip::Out, 7, LEFT);
            // A disconnected explicit destination must not fall back to the
            // sole head.
            draw(Some(fixed(1)), Tip::In, 8, LEFT);
            draw(Some(fixed(1)), Tip::Out, 9, LEFT);
            quiet(&mut primary);
            quiet(&mut scaled);
            draw(None, Tip::In, 10, LEFT);
            enter(&frame(&mut primary, 10), 80., 180., 65535);
            quiet(&mut scaled);
            // Reconnecting the same name cannot adopt a pen already in range.
            server.refresh(|s| {
                s.workspace_replug(1).unwrap();
            });
            draw(Some(fixed(1)), Tip::Motion, 11, (0.25, 0.5));
            assert!(frame(&mut primary, 11).contains(&T::Motion { x: 160., y: 240. }));
            quiet(&mut scaled);
            draw(Some(fixed(1)), Tip::Out, 12, LEFT);
            assert_eq!(frame(&mut primary, 12), [T::Out]);
            draw(Some(fixed(1)), Tip::In, 13, LEFT);
            enter(&frame(&mut scaled, 13), 80., 180., 65535);
            quiet(&mut primary);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn focused_content_excludes_padding_and_revokes_hidden_strokes() {
    run(
        "tablet::focused_content_excludes_padding_and_revokes_hidden_strokes",
        |runtime, server| {
            let mut survivor = window(runtime, server, 1, "Survivor", GREEN);
            let mut target = window(runtime, server, 1, "Letterbox", RED);
            let id = target.client.commit_acked(64, 32, RED).unwrap();
            target.expect(Event::Frame(id));
            target.expect(Event::KeyboardFocus(true));
            reset(&mut survivor);
            // The second slot fits a 64x32 surface into y=[160,320), not the
            // slot height of 480. Probe its top edge in 150% panel pixels.
            server.call(|s| {
                assert_ne!(pixel(s, 1, 600, 210), RED);
                assert_eq!(pixel(s, 1, 600, 270), RED);
            });
            let draw = |phase, time| {
                report(
                    server,
                    7,
                    Some(TabletTarget::FocusedWindow),
                    pen(phase, time, (0.125, 0.125), 1.),
                )
            };
            draw(Tip::In, 1);
            enter(&frame(&mut target, 1), 8., 4., 65535);
            draw(Tip::Down, 2);
            down(&mut target, 2);
            quiet(&mut survivor);
            server.refresh(|s| {
                let (_, workspace) = head(s, 1);
                let window = s
                    .workspace_scene()
                    .unwrap()
                    .desktop()
                    .focused(workspace)
                    .unwrap();
                s.workspace_hide(Placement { window, workspace }).unwrap();
            });
            cancelled(&mut target);
            survivor.expect(Event::KeyboardFocus(true));
            draw(Tip::Motion, 3);
            draw(Tip::Up, 4);
            draw(Tip::Out, 5);
            quiet(&mut target);
            quiet(&mut survivor);
            draw(Tip::In, 6);
            enter(&frame(&mut survivor, 6), 40., 60., 65535);
            draw(Tip::Down, 7);
            down(&mut survivor, 7);
            server.call(|s| assert!(s.request_lock()));
            cancelled(&mut survivor);
            draw(Tip::Motion, 8);
            draw(Tip::Up, 9);
            draw(Tip::Out, 10);
            draw(Tip::In, 11);
            quiet(&mut survivor);
            quiet(&mut target);
            send(server, [Input::DeviceLost { device: 7 }]);
            for app in [&mut survivor, &mut target] {
                assert_eq!(events(app), [T::ToolRemoved, T::TabletRemoved]);
            }
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn late_binding_does_not_join_a_stroke() {
    run(
        "tablet::late_binding_does_not_join_a_stroke",
        |runtime, server| {
            let mut app = window(runtime, server, 0, "Canvas", RED);
            let draw = |sample| report(server, 7, Some(fixed(0)), sample);
            draw(pen(Tip::In, 1, LEFT, 0.));
            enter(&frame(&mut app, 1), 80., 180., 0);
            draw(pen(Tip::Down, 2, LEFT, 1.));
            down(&mut app, 2);
            app.client.release_tablet_seat();
            let _late = app.client.bind_tablet_seat().unwrap();
            let notices = events(&mut app);
            assert!(
                notices.contains(&T::Ready) && notices.iter().all(description),
                "{notices:?}"
            );
            draw(pen(Tip::Motion, 3, (0.25, 0.5), 1. / 3.));
            motion(&frame(&mut app, 3), 160., 240., 21845);
            draw(pen(Tip::Out, 4, LEFT, 0.));
            assert_eq!(frame(&mut app, 4), [T::Up, T::Out]);
            draw(pen(Tip::In, 5, LEFT, 0.));
            let both = events(&mut app);
            assert_eq!(
                both.iter().filter(|e| matches!(e, T::In { .. })).count(),
                2,
                "{both:?}"
            );
            assert_eq!(
                both.iter().filter(|e| **e == T::Frame(5)).count(),
                2,
                "{both:?}"
            );
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn tool_cursor_uses_its_own_hotspot_and_current_proximity() {
    run(
        "tablet::tool_cursor_uses_its_own_hotspot_and_current_proximity",
        |runtime, server| {
            let mut app = window(runtime, server, 0, "Canvas", RED);
            server.input(Motion(260., 80., 1));
            let draw =
                |phase, time, point| report(server, 7, Some(fixed(0)), pen(phase, time, point, 0.));
            let present = |app: &mut Client| {
                app.client.request_frame().unwrap();
                app.expect(Event::Frame(0));
            };
            draw(Tip::In, 2, LEFT);
            let serial = enter(&frame(&mut app, 2), 80., 180., 0);
            let cursor = app.client.cursor_surface();
            let buffer = app.client.shm_buffer(24, 24).unwrap();
            let tool = app.client.tablet_tool(serial).unwrap();
            tool.set_cursor(serial, Some(&cursor), 21, 18);
            cursor.attach(Some(&buffer), 0, 0);
            cursor.damage(0, 0, 24, 24);
            cursor.commit();
            present(&mut app);
            let black = [0; 3];
            server.call(move |s| {
                assert_eq!(pixel(s, 0, 59, 162), black);
                assert_eq!(pixel(s, 0, 58, 162), RED);
                assert_eq!(pixel(s, 0, 59, 161), RED);
                assert_eq!(pixel(s, 0, 239, 62), RED);
            });
            let next = (0.25, 0.5);
            draw(Tip::Motion, 3, next);
            assert!(frame(&mut app, 3).contains(&T::Motion { x: 160., y: 240. }));
            present(&mut app);
            server.call(move |s| {
                assert_eq!(pixel(s, 0, 59, 162), RED);
                assert_eq!(pixel(s, 0, 139, 222), black);
            });
            draw(Tip::Out, 4, next);
            assert_eq!(frame(&mut app, 4), [T::Out]);
            present(&mut app);
            server.call(|s| assert_eq!(pixel(s, 0, 139, 222), RED));
            draw(Tip::In, 5, LEFT);
            let current = enter(&frame(&mut app, 5), 80., 180., 0);
            app.client
                .tablet_tool(current)
                .unwrap()
                .set_cursor(serial, Some(&cursor), 21, 18);
            present(&mut app);
            server.call(|s| assert_eq!(pixel(s, 0, 59, 162), RED));
            app.client
                .tablet_tool(current)
                .unwrap()
                .set_cursor(current, Some(&cursor), 21, 18);
            present(&mut app);
            server.call(move |s| assert_eq!(pixel(s, 0, 59, 162), black));
            cursor.destroy();
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn a_rotated_focused_stroke_cannot_survive_an_away_and_back_click_batch() {
    run(
        "tablet::a_rotated_focused_stroke_cannot_survive_an_away_and_back_click_batch",
        |runtime, server| {
            let mut peer = window(runtime, server, 1, "Other", GREEN);
            let mut app = window(runtime, server, 1, "Letterbox", RED);
            let id = app.client.commit_acked(64, 32, RED).unwrap();
            app.expect(Event::Frame(id));
            app.expect(Event::KeyboardFocus(true));
            server.call(|s| s.workspace_rotate_180(1));
            reset(&mut peer);
            let draw = |phase, time| {
                report(
                    server,
                    13,
                    Some(TabletTarget::FocusedWindow),
                    pen(phase, time, (0.125, 0.125), 1.),
                )
            };
            draw(Tip::In, 1);
            enter(&frame(&mut app, 1), 56., 28., 65535);
            draw(Tip::Down, 2);
            down(&mut app, 2);
            // Both transitions precede the next dispatch and pen sample. A
            // comparison of only the final focus would see the same window.
            server.call(|s| {
                for (time, x) in [(3, 740.), (6, 1080.)] {
                    s.input(Motion(x, 205., time));
                    s.input(Button(BTN_LEFT, true, time + 1));
                    s.input(Button(BTN_LEFT, false, time + 2));
                }
            });
            peer.expect(Event::KeyboardFocus(true));
            app.expect(Event::KeyboardFocus(true));
            cancelled(&mut app);
            draw(Tip::Motion, 9);
            draw(Tip::Up, 10);
            draw(Tip::Out, 11);
            quiet(&mut peer);
            quiet(&mut app);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn stationary_hover_follows_presented_popups_without_replaying_wheel() {
    run(
        "tablet::stationary_hover_follows_presented_popups_without_replaying_wheel",
        |runtime, server| {
            let mut app = window(runtime, server, 0, "Canvas", RED);
            let point = (82. / 640., 80. / 480.);
            let draw = |sample| report(server, 7, Some(fixed(0)), sample);
            draw(Tablet {
                wheel: Some((-15., -1)),
                ..pen(Tip::In, 1, point, 1. / 3.)
            });
            let initial = frame(&mut app, 1);
            let original = enter(&initial, 82., 80., 21845);
            assert!(initial.contains(&T::Wheel {
                degrees: -15.,
                clicks: -1
            }));
            let (_, _, popup) = app.client.show_children().unwrap();
            app.expect(Event::Frame(popup));
            let raised = events(&mut app);
            assert!(
                matches!(
                    raised.as_slice(),
                    [
                        T::Out,
                        T::Frame(_),
                        T::In {
                            surface: Surface::Popup,
                            ..
                        },
                        T::Motion { .. },
                        T::Pressure(21845),
                        T::Frame(_)
                    ]
                ),
                "{raised:?}"
            );
            app.client.request_frame().unwrap();
            app.expect(Event::Frame(0));
            quiet(&mut app);
            app.client.dismiss_popup().unwrap();
            app.client.request_frame().unwrap();
            app.expect(Event::Frame(0));
            let returned = events(&mut app);
            let [T::Out, T::Frame(_), entered @ .., T::Frame(_)] = returned.as_slice() else {
                panic!("{returned:?}");
            };
            assert_ne!(enter(entered, 82., 80., 21845), original);
            assert!(!entered.iter().any(|event| matches!(event, T::Wheel { .. })));
            draw(pen(Tip::Motion, 2, LEFT, 0.));
            motion(&frame(&mut app, 2), 80., 180., 0);
            draw(pen(Tip::Out, 3, LEFT, 0.));
            assert_eq!(frame(&mut app, 3), [T::Out]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn implicit_mouse_grab_suspends_hover_but_never_restarts_a_press() {
    run(
        "tablet::implicit_mouse_grab_suspends_hover_but_never_restarts_a_press",
        |runtime, server| {
            let mut app = window(runtime, server, 0, "Canvas", RED);
            server.input(Motion(260., 80., 1));
            let draw =
                |phase, time, point| report(server, 7, Some(fixed(0)), pen(phase, time, point, 0.));
            draw(Tip::In, 2, LEFT);
            let first = enter(&frame(&mut app, 2), 80., 180., 0);
            server.input(Button(BTN_LEFT, true, 3));
            app.left_button(true, 3);
            assert_eq!(frame(&mut app, 2), [T::Out]);
            draw(Tip::Motion, 4, (0.25, 0.5));
            quiet(&mut app);
            server.input(Button(BTN_LEFT, false, 5));
            app.left_button(false, 5);
            assert_ne!(enter(&frame(&mut app, 4), 160., 240., 0), first);
            draw(Tip::Motion, 6, LEFT);
            motion(&frame(&mut app, 6), 80., 180., 0);
            server.input(Button(BTN_LEFT, true, 7));
            assert_eq!(frame(&mut app, 6), [T::Out]);
            draw(Tip::Down, 8, LEFT);
            server.input(Button(BTN_LEFT, false, 9));
            draw(Tip::Motion, 10, LEFT);
            draw(Tip::Up, 11, LEFT);
            draw(Tip::Out, 12, LEFT);
            quiet(&mut app);
            draw(Tip::In, 13, LEFT);
            enter(&frame(&mut app, 13), 80., 180., 0);
            draw(Tip::Down, 14, LEFT);
            down(&mut app, 14);
            // This entire mouse grab fits between two physical pen samples.
            server.call(|s| {
                s.input(Button(BTN_LEFT, true, 15));
                s.input(Button(BTN_LEFT, false, 16));
            });
            cancelled(&mut app);
            draw(Tip::Motion, 17, LEFT);
            draw(Tip::Up, 18, LEFT);
            draw(Tip::Out, 19, LEFT);
            quiet(&mut app);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn a_consumed_workspace_pan_between_samples_ends_the_stroke() {
    run(
        "tablet::a_consumed_workspace_pan_between_samples_ends_the_stroke",
        |runtime, server| {
            const SUPER: u32 = 125;
            const MIDDLE: u32 = 0x112;
            let mut app = window(runtime, server, 0, "Canvas", RED);
            server.input(Motion(260., 80., 1));
            let draw = |phase, time| report(server, 7, Some(fixed(0)), pen(phase, time, LEFT, 0.));
            draw(Tip::In, 2);
            enter(&frame(&mut app, 2), 80., 180., 0);
            draw(Tip::Down, 3);
            down(&mut app, 3);
            server.call(|s| {
                s.input(Key(SUPER, true, 4));
                s.input(Button(MIDDLE, true, 5));
                let active = s.workspace_scene().unwrap().control().grab().unwrap();
                assert_eq!(active.kind(), Grab::Pan);
                s.input(Button(MIDDLE, false, 6));
                s.input(Key(SUPER, false, 7));
            });
            cancelled(&mut app);
            draw(Tip::Motion, 8);
            draw(Tip::Up, 9);
            draw(Tip::Out, 10);
            quiet(&mut app);
            assert!(
                !app.pending
                    .iter()
                    .any(|event| matches!(event, Event::Button { .. }))
            );
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn an_off_sensor_hover_can_return_but_a_stroke_cannot_restart() {
    run(
        "tablet::an_off_sensor_hover_can_return_but_a_stroke_cannot_restart",
        |runtime, server| {
            let mut app = window(runtime, server, 0, "Canvas", RED);
            let draw = |phase, time, position| {
                report(server, 7, Some(fixed(0)), pen(phase, time, position, 0.))
            };
            draw(Tip::In, 1, (-0.01, 0.5));
            quiet(&mut app);
            draw(Tip::Motion, 2, LEFT);
            enter(&frame(&mut app, 2), 80., 180., 0);
            draw(Tip::Motion, 3, (0.25, 1.01));
            assert_eq!(frame(&mut app, 3), [T::Out]);
            draw(Tip::Motion, 4, LEFT);
            enter(&frame(&mut app, 4), 80., 180., 0);
            draw(Tip::Down, 5, LEFT);
            down(&mut app, 5);
            draw(Tip::Motion, 6, (0.25, -0.01));
            cancelled(&mut app);
            draw(Tip::Motion, 7, LEFT);
            draw(Tip::Up, 8, LEFT);
            draw(Tip::Out, 9, LEFT);
            quiet(&mut app);
            draw(Tip::In, 10, LEFT);
            enter(&frame(&mut app, 10), 80., 180., 0);
        },
    );
}
