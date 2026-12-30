use std::process::Command;

use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::Lifetime;
use yambaru::TestInput::{Key, Motion, Relative};
use yambaru_harness::Surface;
use yambaru_wayland::Session;
use yambaru_wayland::keyboard::Profile;

use super::{Client, Event, Server, isolated, server};

const ESC: u32 = 1;
const SHIFT: u32 = 42;
const SUPER: u32 = 125;

fn run(name: &str, scale: i32, test: fn(&Server, &mut Client)) {
    isolated(
        name,
        |_, exe| Command::new(exe),
        |runtime| {
            server::run_with(runtime, Session::bind_desktop_headless, |server| {
                let keys = Profile::desktop().prepare().unwrap();
                server.call(move |s| s.install_keyboard(keys));
                let mut app = Client::configured(runtime, "Game", 320, 480);
                app.present(320 / scale, 480 / scale);
                app.expect(Event::KeyboardFocus(true));
                server.input(Motion(480., 240., 1));
                app.sync();
                app.pending.clear();
                enter(server, &mut app, scale, 2);
                test(server, &mut app);
            });
        },
    );
}

fn enter(server: &Server, app: &mut Client, scale: i32, time: u32) {
    server.input(Motion(100., 240., time));
    app.expect(Event::PointerFocus(Some(Surface::Toplevel)));
    app.expect(Event::PointerEnter {
        x: 100. / f64::from(scale),
        y: 240. / f64::from(scale),
    });
}

fn reenter(server: &Server, app: &mut Client, time: u32) {
    server.input(Motion(480., 240., time));
    app.expect(Event::PointerFocus(None));
    remaining(app, &[]);
    enter(server, app, 1, time + 1);
}

fn commit(app: &mut Client) {
    app.client.request_frame().unwrap();
    app.expect(Event::Frame(0));
}

fn relative(server: &Server, app: &mut Client, dx: f64, dy: f64, time_us: u64) {
    server.input(Relative(dx, dy, time_us));
    app.expect(Event::Relative {
        time_us,
        delta: (dx, dy),
        unaccelerated: (dx, dy),
    });
}

// Account for both edges of every forwarded key and reject any extra pointer
// or constraint events, including a transient reactivation in the same batch.
fn remaining(app: &mut Client, expected: &[(u32, bool, u32)]) {
    app.sync();
    let mut keys = expected.iter().copied();
    app.pending.retain(|event| match *event {
        Event::Key {
            key, pressed, time, ..
        } => {
            assert_eq!(keys.next(), Some((key, pressed, time)));
            false
        }
        Event::EnterKey(_)
        | Event::KeyboardFocus(_)
        | Event::ShortcutsInhibited(_)
        | Event::PointerFocus(_)
        | Event::PointerEnter { .. }
        | Event::Motion { .. }
        | Event::Relative { .. }
        | Event::Locked(_)
        | Event::Confined(_) => panic!("unexpected {event:?}"),
        _ => true,
    });
    assert_eq!(keys.next(), None);
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn inhibited_lock_needs_exact_escape_and_reentry() {
    run(
        "constraints::inhibited_lock_needs_exact_escape_and_reentry",
        1,
        |server, app| {
            app.client.inhibit_shortcuts().unwrap();
            app.expect(Event::ShortcutsInhibited(true));
            app.client
                .lock_pointer_with(Lifetime::Persistent, None)
                .unwrap();
            app.expect(Event::Locked(true));

            server.input(Key(SUPER, true, 3));
            server.input(Key(SHIFT, true, 4));
            server.input(Key(ESC, true, 5));
            server.input(Key(ESC, false, 6));
            server.input(Key(SHIFT, false, 7));
            relative(server, app, 90., -40., 8_000);
            remaining(
                app,
                &[
                    (SUPER, true, 3),
                    (SHIFT, true, 4),
                    (ESC, true, 5),
                    (ESC, false, 6),
                    (SHIFT, false, 7),
                ],
            );

            server.input(Key(ESC, true, 9));
            app.expect(Event::Locked(false));
            app.expect(Event::ShortcutsInhibited(false));
            commit(app);
            remaining(app, &[]);
            // Start at the locked point, not the accumulated relative delta.
            relative(server, app, 3., -2., 10_000);
            app.expect(Event::Motion { x: 103., y: 238. });
            remaining(app, &[]);

            reenter(server, app, 11);
            app.expect(Event::Locked(true));
            // A repeated down cannot escape the new lock. Releasing Super
            // first must not leak the original Escape up either.
            server.input(Key(ESC, true, 13));
            server.input(Key(SUPER, false, 14));
            server.input(Key(ESC, false, 15));
            relative(server, app, 15., 10., 16_000);
            remaining(app, &[(SUPER, false, 14)]);
        },
    );
}

fn escape(server: &Server, app: &mut Client, time: u32, released: Event) {
    server.input(Key(SUPER, true, time));
    server.input(Key(ESC, true, time + 1));
    app.expect(released);
    server.input(Key(SUPER, false, time + 2));
    server.input(Key(ESC, false, time + 3));
    remaining(app, &[(SUPER, true, time), (SUPER, false, time + 2)]);
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn confinement_escape_blocks_replacement_until_leave() {
    run(
        "constraints::confinement_escape_blocks_replacement_until_leave",
        1,
        |server, app| {
            let region = app.client.region();
            region.add(80, 200, 40, 80);
            let confined = app
                .client
                .confine_pointer(Lifetime::Persistent, Some(&region))
                .unwrap();
            region.destroy();
            app.expect(Event::Confined(true));
            escape(server, app, 3, Event::Confined(false));

            // Leaving and entering just the region is not a surface leave.
            relative(server, app, 60., 0., 7_000);
            app.expect(Event::Motion { x: 160., y: 240. });
            server.input(Motion(100., 240., 8));
            app.expect(Event::Motion { x: 100., y: 240. });
            remaining(app, &[]);
            confined.destroy();
            app.client.lock_pointer().unwrap();
            commit(app);
            remaining(app, &[]);
            reenter(server, app, 9);
            app.expect(Event::Locked(true));
            escape(server, app, 11, Event::Locked(false));

            // Unlike a persistent lock, this expired object stays inert.
            reenter(server, app, 15);
            relative(server, app, 4., 1., 17_000);
            app.expect(Event::Motion { x: 104., y: 241. });
            remaining(app, &[]);
        },
    );
}

fn edge(app: &mut Client, expected_y: f64) {
    let Event::Motion { x, y } = app.take("clipped motion", |e| matches!(e, Event::Motion { .. }))
    else {
        unreachable!()
    };
    assert!((69.0..70.0).contains(&x), "crossed or missed edge: {x}");
    assert_eq!(y, expected_y);
    remaining(app, &[]);
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn confinement_tracks_committed_surface_regions() {
    run(
        "constraints::confinement_tracks_committed_surface_regions",
        2,
        |server, app| {
            // The 160x240 surface fills a 320x480 tile. Both endpoints are
            // allowed, but the path from (50,120) to (130,120) is not.
            let islands = app.client.region();
            islands.add(40, 100, 30, 60);
            islands.add(110, 100, 30, 60);
            let confined = app
                .client
                .confine_pointer(Lifetime::Persistent, Some(&islands))
                .unwrap();
            islands.destroy();
            app.expect(Event::Confined(true));
            relative(server, app, 160., 0., 3_000);
            edge(app, 120.);

            // Pending state does not change the boundary. Keep sliding along
            // the edge, preserving the full relative event in desktop units.
            let right = app.client.region();
            right.add(110, 100, 30, 60);
            confined.set_region(Some(&right));
            right.destroy();
            app.sync();
            relative(server, app, 14., 20., 4_000);
            edge(app, 130.);
            commit(app);
            app.expect(Event::Confined(false));
            remaining(app, &[]);

            server.input(Motion(260., 260., 5));
            app.expect(Event::Motion { x: 130., y: 130. });
            app.expect(Event::Confined(true));
            confined.set_region(None);
            commit(app);
            server.input(Motion(100., 240., 6));
            app.expect(Event::Motion { x: 50., y: 120. });
            remaining(app, &[]);

            // Null removes the constraint region, not the surface input mask.
            let input = app.client.region();
            input.add(0, 0, 160, 240);
            input.subtract(70, 100, 40, 60);
            app.client.surface().set_input_region(Some(&input));
            input.destroy();
            commit(app);
            server.input(Motion(260., 240., 7));
            edge(app, 120.);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn an_unmoving_lock_tracks_only_committed_region_changes() {
    run(
        "constraints::an_unmoving_lock_tracks_only_committed_region_changes",
        1,
        |server, app| {
            let away = app.client.region();
            away.add(200, 200, 40, 80);
            let lock = app
                .client
                .lock_pointer_with(Lifetime::Persistent, Some(&away))
                .unwrap();
            lock.set_region(None);
            remaining(app, &[]);
            commit(app);
            app.expect(Event::Locked(true));
            lock.set_region(Some(&away));
            away.destroy();
            relative(server, app, 40., -30., 3_000);
            remaining(app, &[]);
            commit(app);
            app.expect(Event::Locked(false));
            relative(server, app, 5., 1., 4_000);
            app.expect(Event::Motion { x: 105., y: 241. });
            server.input(Motion(211., 252., 5));
            app.expect(Event::Motion { x: 211., y: 252. });
            app.expect(Event::Locked(true));
            escape(server, app, 6, Event::Locked(false));
            lock.set_region(None);
            commit(app);
            remaining(app, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn fractional_lower_edge_stays_inside_both_regions() {
    isolated(
        "constraints::fractional_lower_edge_stays_inside_both_regions",
        |_, exe| Command::new(exe),
        |runtime| {
            server::run_with(runtime, Session::bind_desktop_headless, |server| {
                let mut app = Client::configured(runtime, "Game", 320, 480);
                app.present(240, 330);
                app.expect(Event::KeyboardFocus(true));
                server.input(Motion(100., 240., 1));
                app.sync();
                app.pending.clear();
                let mask = app.client.region();
                mask.add(0, 1, 240, 329);
                let _constraint = app
                    .client
                    .confine_pointer(Lifetime::Persistent, Some(&mask))
                    .unwrap();
                app.expect(Event::Confined(true));
                // With the 4/3 projection, unmapping the displayed y of local
                // (90, 1) can round down to the forbidden row zero.
                server.input(Motion(120., -100., 2));
                app.expect(Event::Motion { x: 90., y: 1. });
                remaining(&mut app, &[]);
                app.client.surface().set_input_region(Some(&mask));
                mask.destroy();
                commit(&mut app);
                server.input(Motion(160., -100., 3));
                app.expect(Event::Motion { x: 120., y: 1. });
                remaining(&mut app, &[]);
            })
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn raw_diagonal_cannot_tunnel_through_a_hole_outside_the_output() {
    run(
        "constraints::raw_diagonal_cannot_tunnel_through_a_hole_outside_the_output",
        1,
        |server, app| {
            let mask = app.client.region();
            mask.add(0, 0, 320, 480);
            mask.subtract(70, 245, 10, 10);
            let _constraint = app
                .client
                .confine_pointer(Lifetime::Persistent, Some(&mask))
                .unwrap();
            mask.destroy();
            app.expect(Event::Confined(true));
            // The real ray hits the wall; clipping the endpoint to desktop x=0
            // first would miss the hole and let the seat jump through it.
            relative(server, app, -200., 100., 3_000);
            app.expect(Event::Motion { x: 80., y: 340. });
            remaining(app, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn two_masks_on_one_commit_cannot_arm_an_ineligible_one_shot() {
    run(
        "constraints::two_masks_on_one_commit_cannot_arm_an_ineligible_one_shot",
        1,
        |server, app| {
            let away = app.client.region();
            away.add(200, 200, 40, 80);
            let constraint = app
                .client
                .confine_pointer(Lifetime::Oneshot, Some(&away))
                .unwrap();
            // The effective region is unchanged. Neither a transient activation
            // nor a leave of this never-active surface may use up the one-shot.
            constraint.set_region(None);
            app.client.surface().set_input_region(Some(&away));
            away.destroy();
            commit(app);
            app.expect(Event::PointerFocus(None));
            remaining(app, &[]);
            server.input(Motion(210., 230., 3));
            app.expect(Event::PointerFocus(Some(Surface::Toplevel)));
            app.expect(Event::PointerEnter { x: 210., y: 230. });
            app.expect(Event::Confined(true));
            escape(server, app, 4, Event::Confined(false));

            // Destroying the old inert object cannot remove a newer request.
            let lock = app
                .client
                .lock_pointer_with(Lifetime::Persistent, None)
                .unwrap();
            constraint.destroy();
            commit(app);
            remaining(app, &[]);
            server.input(Motion(100., 240., 8));
            app.expect(Event::PointerFocus(None));
            server.input(Motion(211., 240., 9));
            app.expect(Event::PointerFocus(Some(Surface::Toplevel)));
            app.expect(Event::PointerEnter { x: 211., y: 240. });
            app.expect(Event::Locked(true));
            lock.destroy();
            app.sync();
            relative(server, app, 2., 0., 10_000);
            app.expect(Event::Motion { x: 213., y: 240. });
            remaining(app, &[]);
        },
    );
}
