use std::path::Path;
use std::time::Instant;

use yambaru::TestInput::{Button, Key, Motion, RemoveOutput};
use yambaru_core::Placement;
use yambaru_core::control::Transfer;
use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_core::layout::Mode;
use yambaru_harness::{ClientEvent as Event, Surface};
use yambaru_wayland::Session;

use super::{
    BTN_LEFT, Client, GREEN, GUIDE, MIDDLE, RED, RIGHT, SUPER, Server, client_click, head, hover,
    no_shell_edges, pixel, press, release, reset, run, window,
};
use crate::BLUE;

fn columns(runtime: &Path, server: &Server) -> [Client; 3] {
    let mut clients = [("Left", RED), ("Middle", GREEN), ("Right", BLUE)]
        .map(|(name, color)| window(runtime, server, 0, name, color));
    clients[2].expect(Event::KeyboardFocus(true));
    clients.iter_mut().for_each(reset);
    clients
}

fn boundary(server: &Server, x: usize) {
    server.call(move |s| {
        assert_eq!(pixel(s, 0, x - 1, 160), GREEN);
        assert_eq!(pixel(s, 0, x, 160), BLUE);
    });
}

fn passive(app: &mut Client) {
    no_shell_edges(app);
    assert!(
        !app.pending.iter().any(|e| matches!(
            e,
            Event::Configure { .. }
                | Event::Frame(_)
                | Event::PreferredScale(_)
                | Event::KeyboardFocus(_)
                | Event::EnteredOutput(_)
                | Event::LeftOutput(_)
        )),
        "{} got speculative feedback: {:?}",
        app.name,
        app.pending
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn stationary_edge_and_escape() {
    run("drag::strip::stationary_edge_and_escape", dwell);
}

fn dwell(runtime: &Path, server: &Server) {
    let mut apps = columns(runtime, server);
    boundary(server, 160);
    // Start on the empty padding and drag right by exactly 40 logical px.
    press(server, MIDDLE, 520., 240., 1);
    hover(server, 560., 240., 5);
    boundary(server, 200);
    server.call(|s| assert_eq!(pixel(s, 0, 8, 448), GREEN));
    apps.iter_mut().for_each(passive);
    release(server, MIDDLE, 6);
    boundary(server, 200);
    apps.iter_mut().for_each(passive);
    press(server, BTN_LEFT, 480., 240., 10);
    let mut previous = 200;
    let started = Instant::now();
    server.frames(
        |s| s.input(Motion(4., 240., 14)),
        move |s| {
            // The pointer never moves again. Watch the exposed green/blue
            // seam away from the ghost. Several timer ticks can land in a
            // single presentation, but never more than 640 px/s in total.
            let x = (120..640)
                .find(|&x| pixel(s, 0, x, 160) == BLUE)
                .unwrap_or(640);
            assert!(x >= previous, "{previous} -> {x}");
            let limit = started.elapsed().as_nanos() * 640 / 1_000_000_000;
            assert!((x - 200) as u128 <= limit, "edge {x} exceeded {limit}px");
            assert_eq!(pixel(s, 0, x - 1, 160), GREEN);
            previous = x;
            if x < 640 {
                assert!(s.deadline().is_some(), "stalled at {x}");
                return false;
            }
            assert_eq!(pixel(s, 0, 319, 160), RED);
            assert_eq!(pixel(s, 0, 320, 160), GREEN);
            assert_eq!(s.deadline(), None, "clamped edge retained a timer");
            true
        },
    );
    apps.iter_mut().for_each(passive);
    server.refresh(|s| s.input(Key(1, true, 15)));
    boundary(server, 200);
    server.input(Key(1, false, 16));
    server.input(Button(BTN_LEFT, false, 17));
    hover(server, 330., 250., 18);
    boundary(server, 200);
    apps.iter_mut().for_each(passive);
    server.input(Motion(332., 250., 19));
    apps[2].expect(Event::Motion { x: 132., y: 250. });
    client_click(server, &mut apps[2], 20);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn column_and_float_constraints() {
    run("drag::strip::column_and_float_constraints", resize);
}

fn commit(app: &mut Client, width: i32, height: i32) {
    app.configure(width, height);
    assert!(app.client.ack_configure());
    let id = app.client.commit_acked(width, height, RED).unwrap();
    app.expect(Event::Frame(id));
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn resizing_on_another_output_keeps_fullscreen_clear() {
    run(
        "drag::strip::resizing_on_another_output_keeps_fullscreen_clear",
        |runtime, server| {
            let mut full = window(runtime, server, 0, "Full", RED);
            full.client.shell().1.set_fullscreen(None);
            full.sync();
            commit(&mut full, 640, 480);
            assert!(full.client.fullscreen_configured());
            let mut app = window(runtime, server, 1, "Resize", GREEN);
            press(server, RIGHT, 954., 240., 1);
            hover(server, 994., 240., 5);
            server.call(|s| {
                assert_eq!(pixel(s, 1, 536, 210), GUIDE);
                assert_eq!(pixel(s, 1, 12, 672), GREEN);
                assert_eq!(pixel(s, 0, 15, 15), RED);
                assert_eq!(pixel(s, 0, 630, 15), RED);
            });
            release(server, RIGHT, 6);
            commit(&mut app, 360, 480);
        },
    );
}

fn resize(runtime: &Path, server: &Server) {
    let mut app = window(runtime, server, 1, "Resize", RED);
    // The requested 460-pixel column fits the output, but exceeds the
    // committed client maximum. Zero leaves the vertical axis unrestricted.
    app.client.shell().1.set_max_size(400, 0);
    app.client.surface().commit();
    reset(&mut app);
    press(server, RIGHT, 954., 240., 1);
    hover(server, 1094., 240., 5);
    server.call(|s| assert_eq!(pixel(s, 1, 596, 210), GUIDE));
    passive(&mut app);
    release(server, RIGHT, 6);
    commit(&mut app, 400, 480);
    server.call(|s| {
        assert_eq!(pixel(s, 1, 599, 210), RED);
        assert_ne!(pixel(s, 1, 600, 210), RED);
    });
    server.refresh(|s| {
        let (_, workspace) = head(s, 1);
        let window = s
            .workspace_scene()
            .unwrap()
            .desktop()
            .members(workspace)
            .next()
            .unwrap();
        let rect = Rect {
            origin: Point { x: 80, y: 120 },
            size: Size::new(180, 120).unwrap(),
        };
        s.workspace_float(Placement { window, workspace }, Some(rect))
            .unwrap();
    });
    commit(&mut app, 180, 120);
    no_shell_edges(&mut app);
    let (_, role) = app.client.shell();
    role.set_min_size(160, 100);
    role.set_max_size(200, 136);
    app.client.surface().commit();
    reset(&mut app);
    // The lower right corner would grow to 250x180 without the new limits.
    // Guides, committed pixels and post-release hit must all agree.
    press(server, RIGHT, 894., 234., 10);
    hover(server, 964., 294., 14);
    server.call(|s| {
        assert_eq!(pixel(s, 1, 416, 240), GUIDE);
        assert_eq!(pixel(s, 1, 245, 380), GUIDE);
    });
    passive(&mut app);
    release(server, RIGHT, 15);
    commit(&mut app, 200, 136);
    server.input(Motion(760., 150., 16));
    hover(server, 912., 251., 17);
    app.expect(Event::Motion { x: 192., y: 131. });
    server.call(|s| {
        assert_eq!(pixel(s, 1, 419, 250), RED);
        assert_ne!(pixel(s, 1, 420, 250), RED);
        assert_eq!(pixel(s, 1, 220, 383), RED);
        assert_ne!(pixel(s, 1, 220, 384), RED);
    });
    no_shell_edges(&mut app);
    client_click(server, &mut app, 18);

    // Shrink well inside the minimum; the floating top-left stays fixed.
    reset(&mut app);
    press(server, RIGHT, 914., 250., 20);
    hover(server, 834., 166., 24);
    server.call(|s| {
        assert_eq!(pixel(s, 1, 356, 280), GUIDE);
        assert_eq!(pixel(s, 1, 180, 326), GUIDE);
    });
    passive(&mut app);
    release(server, RIGHT, 25);
    commit(&mut app, 160, 100);
    server.call(|s| {
        assert_eq!(pixel(s, 1, 120, 180), RED);
        assert_eq!(pixel(s, 1, 359, 329), RED);
        assert_ne!(pixel(s, 1, 360, 329), RED);
        assert_ne!(pixel(s, 1, 359, 330), RED);
    });
    server.input(Motion(870., 210., 26));
    app.expect(Event::Motion { x: 150., y: 90. });
    no_shell_edges(&mut app);
    client_click(server, &mut app, 27);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn directional_reveal_and_grab() {
    run("drag::strip::directional_reveal_and_grab", direction);
}

fn arrow(s: &mut Session, time: u32) {
    s.input(Key(SUPER, true, time));
    s.input(Key(105, true, time + 1));
    s.input(Key(105, false, time + 2));
    s.input(Key(SUPER, false, time + 3));
}

fn key_pair(app: &mut Client, time: u32) {
    for (pressed, stamp) in [(true, time), (false, time + 1)] {
        app.take("ordinary key", |e| matches!(e, Event::Key { key: 30, pressed: state, time, .. } if *state == pressed && *time == stamp));
    }
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn competing_administrative_focus() {
    run(
        "drag::strip::competing_administrative_focus",
        |runtime, server| {
            let mut source = window(runtime, server, 0, "Unfocused", RED);
            let mut active = window(runtime, server, 1, "Focused", GREEN);
            active.expect(Event::KeyboardFocus(true));
            reset(&mut source);
            reset(&mut active);

            press(server, BTN_LEFT, 160., 240., 1);
            hover(server, 800., 220., 5);
            server.refresh(|s| {
                let control = s.workspace_scene().unwrap().control();
                let anchor = control.grab().unwrap().target().unwrap();
                assert_eq!(anchor.output, head(s, 0).0);
                // During capture the request for the drag anchor only cancels
                // a deferred transfer; it is not permission to steal keyboard.
                assert_eq!(s.workspace_focus(anchor).unwrap(), Transfer::Applied);
            });
            for app in [&mut source, &mut active] {
                no_shell_edges(app);
                assert!(
                    !app.pending
                        .iter()
                        .any(|e| matches!(e, Event::KeyboardFocus(_)))
                );
            }
            server.refresh(|s| s.input(Key(1, true, 6)));
            server.input(Key(1, false, 7));
            for time in [8, 11] {
                server.input(Key(30, true, time));
                server.input(Key(30, false, time + 1));
                key_pair(&mut active, time);
                if time == 8 {
                    server.input(Button(BTN_LEFT, false, 10));
                }
            }
            for app in [&mut source, &mut active] {
                no_shell_edges(app);
                assert!(
                    !app.pending
                        .iter()
                        .any(|e| matches!(e, Event::KeyboardFocus(_) | Event::Key { key: 30, .. }))
                );
            }
        },
    );
}

fn clip_left(server: &Server, [left, middle, right]: &mut [Client; 3]) {
    // Only the arrow can schedule the new presentation. The pointer stays
    // stationary even if focus and recentering need distinct receipts.
    server.frames(
        |s| arrow(s, 10),
        |s| {
            if pixel(s, 0, 479, 160) == GREEN {
                return true;
            }
            assert!(s.deadline().is_some(), "no scheduled focus repaint");
            false
        },
    );
    middle.expect(Event::KeyboardFocus(true));
    right.expect(Event::KeyboardFocus(false));
    boundary(server, 480);

    // Make the previous column fully offscreen without changing keyboard.
    press(server, MIDDLE, 320., 220., 14);
    hover(server, 160., 220., 18);
    release(server, MIDDLE, 19);
    boundary(server, 320);
    left.take("clipped output", |e| matches!(e, Event::LeftOutput(_)));
    for app in [left, middle, right] {
        no_shell_edges(app);
        reset(app);
    }
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn unplug_during_reveal() {
    run("drag::strip::unplug_during_reveal", |runtime, server| {
        let mut survivor = window(runtime, server, 1, "Survivor", GREEN);
        survivor.expect(Event::KeyboardFocus(true));
        let mut columns = columns(runtime, server);
        survivor.expect(Event::KeyboardFocus(false));
        clip_left(server, &mut columns);
        reset(&mut survivor);
        let [mut left, mut middle, mut right] = columns;

        // A real client resize on the other head delays the joint receipt.
        // Retire the reveal's destination while that configure is outstanding.
        server.refresh(|s| {
            let before = s.workspace_frame();
            let (_, workspace) = head(s, 1);
            s.workspace_layout(workspace, Mode::Master).unwrap();
            arrow(s, 20);
            assert!(s.dispatch().unwrap());
            assert_eq!(s.workspace_frame(), before, "unexpected reveal receipt");
            s.input(RemoveOutput(0));
        });
        survivor.configure(640, 480);
        middle.expect(Event::KeyboardFocus(false));
        survivor.sync();
        assert_eq!(survivor.client.keyboard_focus(), Some(Surface::Toplevel));
        survivor.expect(Event::KeyboardFocus(true));
        server.input(Key(30, true, 24));
        server.input(Key(30, false, 25));
        key_pair(&mut survivor, 24);
        // A late response to the held configure must not revive the old
        // reveal or cause a second handoff on the surviving head.
        assert!(survivor.client.ack_configure());
        let buffer = survivor.client.commit_acked(640, 480, GREEN).unwrap();
        survivor.expect(Event::Frame(buffer));
        server.input(Key(30, true, 26));
        server.input(Key(30, false, 27));
        key_pair(&mut survivor, 26);
        for app in [&mut left, &mut middle, &mut right, &mut survivor] {
            no_shell_edges(app);
            assert!(
                !app.pending.iter().any(|event| matches!(
                    event,
                    Event::KeyboardFocus(_) | Event::Key { key: 30, .. }
                )),
                "{}: {:?}",
                app.name,
                app.pending
            );
        }
    });
}

fn direction(runtime: &Path, server: &Server) {
    let mut clients = columns(runtime, server);
    let [_, middle, right] = &mut clients;
    // An existing client press owns its release, and an arrow during that
    // grab must neither switch keyboard nor replay later on button-up.
    server.input(Motion(300., 240., 1));
    server.input(Button(BTN_LEFT, true, 2));
    right.left_button(true, 2);
    server.call(|s| arrow(s, 3));
    server.input(Button(BTN_LEFT, false, 7));
    right.left_button(false, 7);
    server.input(Key(30, true, 8));
    server.input(Key(30, false, 9));
    key_pair(right, 8);
    middle.sync();
    assert!(!middle.pending.contains(&Event::KeyboardFocus(true)));
    clip_left(server, &mut clients);
    let [mut left, mut middle, mut right] = clients;

    // No frame can be confirmed inside this dispatch. Even a valid request
    // cannot deliver input to the hidden neighbor based on the future plan.
    server.refresh(|s| {
        arrow(s, 20);
        s.input(Key(31, true, 24));
        s.input(Key(31, false, 25));
    });
    left.output();
    left.expect(Event::KeyboardFocus(true));
    middle.expect(Event::KeyboardFocus(false));
    server.call(|s| assert_eq!(pixel(s, 0, 300, 170), RED));
    server.input(Key(30, true, 26));
    server.input(Key(30, false, 27));
    key_pair(&mut left, 26);
    server.call(|s| arrow(s, 28));
    for app in [&mut left, &mut middle, &mut right] {
        no_shell_edges(app);
        assert!(
            !app.pending
                .iter()
                .any(|event| matches!(event, Event::Key { key: 30, .. } | Event::KeyboardFocus(_)))
        );
    }
    assert!(
        !left
            .pending
            .iter()
            .any(|event| matches!(event, Event::Key { key: 31, .. }))
    );
}
