//! Real idle and inhibition objects on an ordinary XDG client's connection.
//! Input enters through the private harness's native seat adapter.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use client::Edge::{Idle, Resumed};
use client::Probe;
use common::{BTN_LEFT, Client, isolated};
use server::{Server, attach, head, pixel};
use yambaru::TestInput;
use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_harness::ClientEvent;
use yambaru_wayland::native::Event;

mod client;
#[path = "../support/common.rs"]
mod common;
mod presentation;
#[path = "../support/server.rs"]
mod server;

const RED: [u8; 3] = [255, 0, 0];

fn run(name: &str, test: fn(&Path, &Server)) {
    isolated(
        name,
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| test(runtime, server)),
    );
}

fn motion(server: &Server) {
    server.call(|session| {
        for time_us in [1_000, 2_000] {
            session.workspace_input(Event::Motion {
                delta: (1., 0.),
                raw: (1., 0.),
                time_us,
            });
        }
    });
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn independent_deadlines() {
    run("independent_deadlines", |runtime, server| {
        let mut app = Client::configured(runtime, "Quiet", 320, 480);
        let mut probe = Probe::bind(&mut app);
        let later = probe.watch(u32::MAX);
        let start = Instant::now();
        let sooner = probe.watch(75);
        probe.destroy_managers();
        probe.wait(&[Idle(75)]);
        assert!(start.elapsed() >= Duration::from_millis(75));
        let start = Instant::now();
        motion(server);
        probe.wait(&[Resumed(75), Idle(75)]);
        assert!(start.elapsed() >= Duration::from_millis(75));
        server
            .call(|s| assert!(s.deadline().unwrap() > Instant::now() + Duration::from_secs(3600)));
        later.destroy();
        probe.expect(&mut app, &[]);
        server.call(|s| assert!(s.deadline().is_none()));
        sooner.destroy();
        app.sync();
        motion(server);
        probe.expect(&mut app, &[]);
    });
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn lock_deadline_tracks_only_active_protection() {
    run(
        "lock_deadline_tracks_only_active_protection",
        |runtime, server| {
            let mut app = Client::configured(runtime, "Observer", 320, 480);
            app.present(320, 480);
            let mut probe = Probe::bind(&mut app);
            let _watch = probe.watch(60_000);
            probe.expect(&mut app, &[]);
            server.call(|s| {
                assert_eq!(s.idle_lock_deadline(), None);
                s.set_idle_lock(Some(Duration::from_secs(120))).unwrap();
                assert!(s.deadline().unwrap() < s.idle_lock_deadline().unwrap());
            });

            let inhibitor = probe.inhibit(&app);
            probe.expect(&mut app, &[]);
            server.call(|s| assert_eq!(s.idle_lock_deadline(), None));
            inhibitor.destroy();
            probe.expect(&mut app, &[]);

            // Both observations precede the next ordinary display dispatch.
            server.call(|s| {
                let due = s.backdate_idle_lock().unwrap();
                assert!(due <= Instant::now());
                assert_eq!(s.idle_lock_deadline(), Some(due));
                assert!(!s.locked());
            });
            server.call(|s| {
                assert!(s.locked());
                assert_eq!(s.idle_lock_deadline(), None);
            });
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn only_seat_activity_resumes() {
    run("only_seat_activity_resumes", |runtime, server| {
        let mut app = Client::configured(runtime, "Input", 320, 480);
        app.present(320, 480);
        server.input(TestInput::Motion(220., 240., 1));
        let mut probe = Probe::bind(&mut app);
        let watch = probe.watch(0);
        probe.expect(&mut app, &[Idle(0)]);
        app.present(320, 480);
        server.call(|s| {
            s.workspace_input(Event::KeyRevoked {
                device: 1,
                code: 30,
            })
        });
        probe.expect(&mut app, &[]);

        server.call(|s| {
            s.workspace_input(Event::Button {
                device: 2,
                code: BTN_LEFT,
                down: true,
                time: 10,
                cancelled: false,
            })
        });
        app.left_button(true, 10);
        probe.expect(&mut app, &[Resumed(0), Idle(0)]);
        server.call(|s| {
            s.workspace_input(Event::Button {
                device: 2,
                code: BTN_LEFT,
                down: false,
                time: 11,
                cancelled: true,
            })
        });
        app.left_button(false, 11);
        probe.expect(&mut app, &[]);

        server.call(|s| {
            for (down, time) in [(true, 12), (false, 13)] {
                s.workspace_input(Event::Key {
                    device: 1,
                    code: 30,
                    down,
                    time,
                    cancelled: false,
                });
            }
        });
        app.take("key press", |e| {
            matches!(
                e,
                ClientEvent::Key {
                    key: 30,
                    pressed: true,
                    ..
                }
            )
        });
        probe.expect(&mut app, &[Resumed(0), Idle(0)]);
        watch.destroy();
        app.sync();
    });
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn inhibition_follows_presentation() {
    run("inhibition_follows_presentation", |runtime, server| {
        let mut app = Client::configured(runtime, "Movie", 320, 480);
        let mut probe = Probe::bind(&mut app);
        let first = probe.inhibit(&app);
        let second = probe.inhibit(&app);
        let _watch = probe.watch(0);
        probe.expect(&mut app, &[Idle(0)]);
        assert!(app.client.ack_configure());
        attach(&mut app, 320, RED);
        let output = app.output();
        let (home, away) = server.call(|s| {
            let (id, home) = head(s, 0);
            let desktop = s.workspace_scene().unwrap().desktop();
            assert_eq!(pixel(s, 0, 220, 240), RED);
            (home, *desktop.list(id).unwrap().last().unwrap())
        });
        assert_ne!(home, away);
        // Becoming visible after idling is not itself a wakeup.
        probe.expect(&mut app, &[]);
        motion(server);
        probe.expect(&mut app, &[Resumed(0)]);
        first.destroy();
        probe.expect(&mut app, &[]);

        server.refresh(move |s| s.workspace_activate(away).unwrap());
        app.expect(ClientEvent::LeftOutput(output));
        server.call(|s| assert_ne!(pixel(s, 0, 220, 240), RED));
        probe.expect(&mut app, &[Idle(0)]);
        server.refresh(move |s| s.workspace_activate(home).unwrap());
        app.expect(ClientEvent::EnteredOutput(output));
        server.call(|s| assert_eq!(pixel(s, 0, 220, 240), RED));
        motion(server);
        probe.expect(&mut app, &[Resumed(0)]);
        second.destroy();
        probe.expect(&mut app, &[Idle(0)]);

        let _retained = probe.inhibit(&app);
        probe.destroy_managers();
        probe.expect(&mut app, &[]);
        motion(server);
        probe.expect(&mut app, &[Resumed(0)]);
        app.client.close().unwrap();
        probe.wait(&[Idle(0)]);
    });
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn focus_is_not_visibility() {
    run("focus_is_not_visibility", |runtime, server| {
        let mut app = Client::configured(runtime, "Movie", 320, 480);
        assert!(app.client.ack_configure());
        attach(&mut app, 320, RED);
        let mut probe = Probe::bind(&mut app);
        let _inhibitor = probe.inhibit(&app);
        let _watch = probe.watch(0);
        probe.expect(&mut app, &[]);

        let mut front = Client::configured(runtime, "Other", 320, 480);
        front.present(320, 480);
        front.expect(ClientEvent::KeyboardFocus(true));
        app.expect(ClientEvent::KeyboardFocus(false));
        let placement = server.call(|s| {
            let (output, _) = head(s, 0);
            assert_eq!(pixel(s, 0, 220, 240), RED);
            s.workspace_scene()
                .unwrap()
                .views(output)
                .find(|view| view.slot.origin.x == 320)
                .unwrap()
                .target
                .placement
        });
        probe.expect(&mut app, &[]);

        let move_front = |x| {
            server.refresh(move |s| {
                let bounds = Rect {
                    origin: Point { x, y: 0 },
                    size: Size::new(320, 480).unwrap(),
                };
                s.workspace_float(placement, Some(bounds)).unwrap();
            });
        };
        move_front(0);
        server.call(|s| assert_eq!(pixel(s, 0, 220, 240), [0; 3]));
        probe.expect(&mut app, &[Idle(0)]);
        move_front(160);
        server.call(|s| {
            assert_eq!(pixel(s, 0, 120, 240), RED);
            assert_eq!(pixel(s, 0, 220, 240), [0; 3]);
        });
        motion(server);
        probe.expect(&mut app, &[Resumed(0)]);
    });
}
#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn lock_silences_observers() {
    run("lock_silences_observers", |runtime, server| {
        let mut app = Client::configured(runtime, "Observer", 320, 480);
        let mut probe = Probe::bind(&mut app);
        let _before = probe.watch(0);
        probe.expect(&mut app, &[Idle(0)]);
        server.refresh(|s| s.workspace_open_on(0).unwrap());
        server.at_deadline(
            |s| {
                assert!(s.deadline().is_none());
                s.set_idle_lock(Some(Duration::from_millis(250))).unwrap();
            },
            |s| assert!(!s.locked()),
        );
        server.call(|s| assert!(s.locked()));
        let _during = probe.watch(0);
        probe.expect(&mut app, &[]);
        motion(server);
        probe.expect(&mut app, &[]);
        server.call(|s| {
            s.set_idle_lock(None).unwrap();
            assert!(s.locked());
        });
    });
}
