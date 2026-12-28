//! Observe the headless scanout and three independent Wayland connections.
//! Only the private socket pair belongs to the locker. No launcher, host
//! display, authentication service or user input participates in these tests.

use std::path::Path;
use std::process::Command;

use client::{Locker, Observer};
use common::{BTN_LEFT, Client, isolated};
use server::{Server, attach, head, pixel};
use yambaru::TestInput::{Button, Key, Motion, RemoveOutput};
use yambaru_core::layout::Mode;
use yambaru_harness::{ClientEvent as Event, Surface, XdgClient};
use yambaru_wayland::Session;

mod client;
#[path = "../support/common.rs"]
mod common;
#[path = "../support/server.rs"]
mod server;

const BLACK: [u8; 3] = [0; 3];
const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const GREEN: [u8; 3] = [0, 255, 0];
const CYAN: [u8; 3] = [0, 255, 255];
const YELLOW: [u8; 3] = [255, 255, 0];
const MAGENTA: [u8; 3] = [255, 0, 255];
const F1: u32 = 59;
const F2: u32 = 60;

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn late_first_buffer_cannot_steal_focus_after_unlock() {
    run(
        "late_first_buffer_cannot_steal_focus_after_unlock",
        late_first_buffer,
    );
}

fn late_first_buffer(runtime: &Path, server: &Server) {
    first_black(server, |s| assert!(s.request_lock()));
    let mut locker = Locker::request(server);
    locker.wait_locked();
    // Register while covered, without any previous keyboard focus to
    // restore. Only the empty initial XDG commit crosses this boundary.
    let name = "Late";
    let mut app = Client {
        name,
        client: XdgClient::connect(&runtime.join(common::DISPLAY), name).unwrap(),
        pending: Vec::new(),
        last: 0,
    };
    hidden(&mut app);
    let mut registry = Observer::new(&app);
    let scaled = output(&mut app, (960, 720));
    locker.indicator(scaled, GREEN, MAGENTA, CYAN, || {
        server.call(|s| indicator(s, MAGENTA));
    });
    server.call(|s| indicator(s, CYAN));
    registry.check();

    locker.unlock_after_flip(server);
    app.configure(320, 480);
    assert!(app.client.ack_configure());
    attach(&mut app, 320, RED);
    server.call(|s| assert_eq!(pixel(s, 0, 140, 200), RED));
    tap(server, 1);
    app.sync();
    assert_eq!(app.client.keyboard_focus(), None);
    assert!(
        !app.pending.iter().any(|event| matches!(
            event,
            Event::KeyboardFocus(true) | Event::EnterKey(_) | Event::Key { .. }
        )),
        "focus stolen by late first buffer: {:?}",
        app.pending
    );

    server.input(Motion(140., 200., 3));
    server.input(Button(BTN_LEFT, true, 4));
    app.left_button(true, 4);
    server.input(Button(BTN_LEFT, false, 5));
    app.left_button(false, 5);
    tap(server, 6);
    received(&mut app, Surface::Toplevel, 6);
}

fn indicator(s: &Session, color: [u8; 3]) {
    covered(s, BLACK, GREEN);
    // Logical rectangle (104,140) + 32x24, scaled once by 3/2.
    for (x, y) in [(157, 211), (180, 228), (202, 244)] {
        assert_eq!(pixel(s, 1, x, y), color, "indicator {x},{y}");
    }
    for (x, y) in [(154, 228), (205, 228), (180, 208), (180, 247)] {
        assert_eq!(pixel(s, 1, x, y), GREEN, "retained root {x},{y}");
    }
}

fn run(name: &str, test: fn(&Path, &Server)) {
    isolated(
        name,
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| test(runtime, server)),
    );
}

fn window(
    runtime: &Path,
    server: &Server,
    output: usize,
    title: &'static str,
    rgb: [u8; 3],
) -> (Client, u32) {
    server.call(move |s| s.workspace_open_on(output).unwrap());
    let mut app = Client::configured(runtime, title, 320, 480);
    app.client.set_app_id(title);
    assert!(app.client.ack_configure());
    attach(&mut app, 320, rgb);
    let global = app.output();
    app.expect(Event::PreferredScale(if output == 0 { 120 } else { 180 }));
    (app, global)
}

fn covered(s: &Session, left: [u8; 3], right: [u8; 3]) {
    assert!(s.lock_covered());
    // Corners, the occupied XDG column, its popup and synchronized children,
    // the far edge of the second column, and the transparent lock stripe.
    for (id, w, h, stripe, color) in [(0, 640, 480, 170, left), (1, 960, 720, 255, right)] {
        for (x, y) in [
            (0, 0),
            (w - 1, 0),
            (0, h - 1),
            (w - 1, h - 1),
            (20, 20),
            (20, 40),
            (60, 60),
            (70, 75),
            (w / 3, h / 2),
            (w - 1, h / 2),
        ] {
            assert_eq!(pixel(s, id, x, y), color, "output {id} at {x},{y}");
        }
        assert_eq!(pixel(s, id, stripe, h / 2), BLACK, "output {id} stripe");
    }
}

fn first_black(server: &Server, change: impl FnOnce(&mut Session) + Send + 'static) {
    server.frames(change, |s| {
        covered(s, BLACK, BLACK);
        true
    });
}

fn hidden(app: &mut Client) {
    app.sync();
    assert_eq!(app.client.keyboard_focus(), None);
    assert!(
        !app.pending.iter().any(|event| matches!(
            event,
            Event::KeyboardFocus(true)
                | Event::PointerFocus(Some(_))
                | Event::EnterKey(_)
                | Event::Key { .. }
                | Event::Button { .. }
                | Event::Motion { .. }
                | Event::Relative { .. }
                | Event::Frame(_)
        )),
        "delivery under cover on {}: {:?}",
        app.name,
        app.pending
    );
}

fn tap(server: &Server, time: u32) {
    server.input(Key(F1, true, time));
    server.input(Key(F1, false, time + 1));
}

fn received(app: &mut Client, surface: Surface, start: u32) {
    app.sync();
    assert_eq!(app.client.keyboard_focus(), Some(surface));
    let keys = app.pending.iter().filter_map(|event| match *event {
        Event::Key {
            key, time, pressed, ..
        } => Some((key, pressed, time)),
        _ => None,
    });
    assert!(
        keys.eq([(F1, true, start), (F1, false, start + 1)]),
        "{:?}",
        app.pending
    );
    assert!(
        !app.pending
            .iter()
            .any(|event| matches!(event, Event::EnterKey(_) | Event::Button { .. }))
    );
}

fn popup(server: &Server, app: &mut Client) {
    server.input(Motion(110., 80., 1));
    app.expect(Event::PointerFocus(Some(Surface::Toplevel)));
    server.input(Button(BTN_LEFT, true, 2));
    let serial = app.left_button(true, 2);
    let (a, b, popup) = app.client.show_grabbed_children(serial).unwrap();
    app.expect(Event::PopupConfigured {
        x: 65,
        y: 69,
        width: 32,
        height: 24,
    });
    app.expect(Event::Frame(popup));
    server.input(Button(BTN_LEFT, false, 3));
    app.left_button(false, 3);
    attach(app, 320, RED);
    app.expect(Event::Frame(a));
    app.expect(Event::Frame(b));
    server.input(Motion(82., 80., 4));
    app.expect(Event::PointerFocus(Some(Surface::Popup)));
    tap(server, 4);
    received(app, Surface::Popup, 4);
    server.call(|s| {
        // The workspace badge covers y=8..32 over the black 50x50 child.
        // Probe the badge, exposed child, red gap and grabbed popup at the
        // same positions checked on the first black and subsequent UI frames.
        let badge = pixel(s, 0, 20, 20);
        assert_ne!(badge, BLACK, "badge indistinguishable from child");
        assert_ne!(badge, RED, "badge indistinguishable from parent");
        assert_eq!(pixel(s, 0, 20, 40), BLACK);
        assert_eq!(pixel(s, 0, 60, 60), RED);
        assert_eq!(pixel(s, 0, 70, 75), BLACK);
        assert_eq!(pixel(s, 0, 170, 240), RED);
        assert_eq!(pixel(s, 1, 255, 360), BLUE);
    });
}

fn replug(server: &Server, app: &mut Client, old: u32, left: [u8; 3]) -> u32 {
    server.input(RemoveOutput(1));
    app.expect(Event::GlobalRemoved(old));
    server.frames(
        |s| {
            s.workspace_replug(1).unwrap();
            assert!(
                !s.lock_covered(),
                "a survivor cannot cover a new generation"
            );
        },
        move |s| {
            covered(s, left, BLACK);
            true
        },
    );
    app.sync();
    let global = output(app, (960, 720));
    assert_ne!(old, global);
    global
}

fn output(app: &mut Client, mode: (i32, i32)) -> u32 {
    // Dispatch the registry announcement, then the mode of the newly bound
    // output. No desktop wl_surface.enter is required under cover.
    app.sync();
    *app.client
        .outputs()
        .iter()
        .find(|(_, info)| info.mode == Some(mode))
        .expect("output mode")
        .0
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn unlock_restores_the_live_owner_after_sole_head_replug() {
    run(
        "unlock_restores_the_live_owner_after_sole_head_replug",
        sole_head,
    );
}

fn sole_head(runtime: &Path, server: &Server) {
    server.input(RemoveOutput(1));
    let (mut app, global) = window(runtime, server, 0, "Terminal", RED);
    let (old, workspace) = server.call(|s| head(s, 0));
    tap(server, 1);
    received(&mut app, Surface::Toplevel, 1);
    app.pending.clear();

    server.frames(
        |s| assert!(s.request_lock()),
        |s| {
            assert_eq!(pixel(s, 0, 210, 240), BLACK);
            true
        },
    );
    app.expect(Event::KeyboardFocus(false));
    let mut locker = Locker::request(server);
    locker.wait_locked();
    locker.paint(global, GREEN);
    server.call(|s| assert_eq!(pixel(s, 0, 210, 240), GREEN));
    tap(server, 3);
    locker.keys(&[(F1, true, 3), (F1, false, 4)]);

    server.input(RemoveOutput(0));
    app.expect(Event::GlobalRemoved(global));
    server.input(Key(F2, true, 5));
    hidden(&mut app);
    locker.keys(&[]);
    server.frames(
        move |s| assert_ne!(s.workspace_replug(0).unwrap(), old),
        |s| {
            assert_eq!(pixel(s, 0, 210, 240), BLACK);
            assert!(!s.locker_ready());
            true
        },
    );
    hidden(&mut app);
    let replacement = output(&mut app, (640, 480));
    assert_ne!(replacement, global);
    locker.paint(replacement, CYAN);
    server.call(|s| {
        assert_eq!(pixel(s, 0, 210, 240), CYAN);
        assert!(s.locker_ready());
    });
    server.input(Key(F2, false, 6));
    tap(server, 7);
    locker.keys(&[(F1, true, 7), (F1, false, 8)]);
    hidden(&mut app);

    // A terminal waiting for input has no reason to redraw or request
    // activation. The compositor must present its retained buffer on the
    // new output and restore its keyboard without a click or client commit.
    locker.unlock_after_flip(server);
    server.call(move |s| {
        let (current, shown) = head(s, 0);
        assert_ne!(current, old);
        assert_eq!(shown, workspace);
        assert_eq!(pixel(s, 0, 210, 240), RED);
    });
    assert_eq!(app.output(), replacement);
    tap(server, 9);
    received(&mut app, Surface::Toplevel, 9);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn unlock_does_not_transfer_a_closed_owners_keys_to_its_neighbor() {
    run(
        "unlock_does_not_transfer_a_closed_owners_keys_to_its_neighbor",
        closed_owner,
    );
}

fn closed_owner(runtime: &Path, server: &Server) {
    server.input(RemoveOutput(1));
    let (mut neighbor, global) = window(runtime, server, 0, "Neighbor", BLUE);
    neighbor.expect(Event::KeyboardFocus(true));
    let (mut owner, _) = window(runtime, server, 0, "Terminal", RED);
    neighbor.expect(Event::KeyboardFocus(false));
    neighbor.pending.clear();
    tap(server, 1);
    received(&mut owner, Surface::Toplevel, 1);
    let old = server.call(|s| head(s, 0).0);

    server.frames(
        |s| assert!(s.request_lock()),
        |s| {
            assert_eq!(pixel(s, 0, 210, 240), BLACK);
            true
        },
    );
    owner.expect(Event::KeyboardFocus(false));
    let mut locker = Locker::request(server);
    locker.wait_locked();
    locker.paint(global, GREEN);
    // Destroy the focused XDG role under cover, including a display sync.
    // The other client is a previously focused, still-visible participant
    // in the same workspace, not a late or unconfigured window.
    owner.client.close().unwrap();
    server.input(RemoveOutput(0));
    neighbor.expect(Event::GlobalRemoved(global));
    hidden(&mut neighbor);
    server.frames(
        move |s| assert_ne!(s.workspace_replug(0).unwrap(), old),
        |s| {
            assert_eq!(pixel(s, 0, 210, 240), BLACK);
            true
        },
    );
    hidden(&mut neighbor);
    let replacement = output(&mut neighbor, (640, 480));
    assert_ne!(replacement, global);
    locker.paint(replacement, CYAN);
    tap(server, 3);
    locker.keys(&[(F1, true, 3), (F1, false, 4)]);
    hidden(&mut neighbor);

    locker.unlock_after_flip(server);
    server.call(|s| assert_eq!(pixel(s, 0, 210, 240), BLUE));
    assert_eq!(neighbor.output(), replacement);
    tap(server, 5);
    neighbor.sync();
    assert_eq!(neighbor.client.keyboard_focus(), None);
    assert!(
        !neighbor.pending.iter().any(|event| matches!(
            event,
            Event::KeyboardFocus(true) | Event::EnterKey(_) | Event::Key { .. }
        )),
        "neighbor inherited keyboard authority: {:?}",
        neighbor.pending
    );

    // Prove the neighbor's keyboard is functional, but only after a new
    // user action deliberately selects it.
    server.input(Motion(210., 240., 7));
    server.input(Button(BTN_LEFT, true, 8));
    neighbor.left_button(true, 8);
    server.input(Button(BTN_LEFT, false, 9));
    neighbor.left_button(false, 9);
    tap(server, 10);
    received(&mut neighbor, Surface::Toplevel, 10);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn popup_and_hotplug_survive_locker_loss() {
    run("popup_and_hotplug_survive_locker_loss", recovery);
}

fn recovery(runtime: &Path, server: &Server) {
    let (mut dock, right) = window(runtime, server, 1, "Dock", BLUE);
    let (mut app, left) = window(runtime, server, 0, "swaylock", RED);
    let mut registry = Observer::new(&app);
    popup(server, &mut app);
    for window in [&mut app, &mut dock] {
        window.sync();
        window.pending.clear();
    }

    server.input(Key(F2, true, 6));
    app.take("popup held key", |event| {
        matches!(
            event,
            Event::Key {
                key: F2,
                pressed: true,
                time: 6,
                ..
            }
        )
    });
    // The popup has both grabs. Even the interval before a locker connects
    // must consume input, including events in the very same dispatch turn.
    first_black(server, |s| {
        assert!(s.request_lock());
        assert!(!s.lock_covered(), "still displaying the desktop");
        s.input(Key(F1, true, 7));
        s.input(Key(F1, false, 8));
    });
    let interval = server.call(|s| {
        let interval = s.lock_interval().unwrap();
        assert!(s.request_lock());
        assert_eq!(s.lock_interval(), Some(interval));
        assert!(s.lock_covered());
        assert!(!s.locker_ready());
        interval
    });
    app.expect(Event::KeyboardFocus(false));
    server.input(Motion(79., 78., 9));
    server.input(Button(BTN_LEFT, true, 10));
    server.input(Button(BTN_LEFT, false, 11));
    hidden(&mut app);
    hidden(&mut dock);

    let mut locker = Locker::request(server);
    locker.wait_locked();
    registry.check();
    let mut late = Observer::new(&dock);
    locker.reject_competition(server);
    locker.paint(left, GREEN);
    server.call(|s| covered(s, GREEN, BLACK));
    server.input(Key(F2, false, 11));
    locker.keys(&[]);
    locker.paint(right, CYAN);
    server.call(move |s| {
        assert!(!s.request_lock());
        assert_eq!(s.lock_interval(), Some(interval));
        covered(s, GREEN, CYAN);
    });
    let right = replug(server, &mut dock, right, GREEN);
    locker.paint(right, CYAN);
    server.call(|s| covered(s, GREEN, CYAN));
    tap(server, 12);
    server.input(Key(F2, true, 14));
    locker.keys(&[(F1, true, 12), (F1, false, 13), (F2, true, 14)]);

    // Do not send a destructor or unlock. Lose the entire socket between
    // dispatches, preserving the held key across two different authorities.
    first_black(server, move |_| drop(locker));
    tap(server, 15);
    let right = replug(server, &mut dock, right, BLACK);
    hidden(&mut app);
    hidden(&mut dock);
    app.client.dismiss_popup().unwrap();
    let fresh_left = app.client.commit_acked(320, 480, YELLOW).unwrap();
    let fresh_right = dock.client.commit_acked(320, 480, MAGENTA).unwrap();
    hidden(&mut app);
    hidden(&mut dock);

    let mut replacement = Locker::request(server);
    replacement.wait_locked();
    server.call(move |s| {
        assert_eq!(s.lock_interval(), Some(interval));
        covered(s, BLACK, BLACK);
    });
    replacement.paint(left, CYAN);
    replacement.paint(right, GREEN);
    server.call(|s| covered(s, CYAN, GREEN));
    registry.check();
    late.check();
    server.input(Key(F2, false, 17));
    tap(server, 18);
    server.input(Key(F2, true, 20));
    replacement.keys(&[(F1, true, 18), (F1, false, 19), (F2, true, 20)]);
    hidden(&mut app);
    hidden(&mut dock);

    replacement.unlock();
    app.expect(Event::Frame(fresh_left));
    dock.expect(Event::Frame(fresh_right));
    server.call(|s| {
        assert!(!s.lock_covered());
        assert_eq!(s.lock_interval(), None);
        assert_eq!(pixel(s, 0, 170, 240), YELLOW);
        assert_eq!(pixel(s, 1, 255, 360), MAGENTA);
    });
    server.input(Motion(200., 240., 21));
    server.input(Button(BTN_LEFT, true, 22));
    app.left_button(true, 22);
    server.input(Button(BTN_LEFT, false, 23));
    app.left_button(false, 23);
    server.input(Key(F2, false, 24));
    tap(server, 25);
    received(&mut app, Surface::Toplevel, 25);
    dock.sync();
    assert!(!dock.pending.iter().any(|event| matches!(
        event,
        Event::Key { .. } | Event::EnterKey(_) | Event::Button { .. }
    )));
    registry.check();
    late.check();
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn reaped_locker_cannot_unlock_through_a_retained_socket() {
    run(
        "reaped_locker_cannot_unlock_through_a_retained_socket",
        retained,
    );
}

fn retained(runtime: &Path, server: &Server) {
    let (mut app, left) = window(runtime, server, 0, "Document", RED);
    app.sync();
    app.pending.clear();
    first_black(server, |s| assert!(s.request_lock()));
    let mut prior = Locker::request(server);
    prior.wait_locked();
    prior.paint(left, GREEN);
    server.call(|s| covered(s, GREEN, BLACK));

    // The supervisor observes direct-child exit even if another process
    // still holds the endpoint. Revoke the role before replacing the peer.
    first_black(server, |s| {
        s.locker_exited();
        assert!(!s.lock_covered(), "withdrawn UI receipt survived peer loss");
    });
    let mut active = Locker::request(server);
    active.wait_locked();
    active.paint(left, CYAN);
    prior.revoked();
    tap(server, 1);
    active.keys(&[(F1, true, 1), (F1, false, 2)]);
    hidden(&mut app);
    server.call(|s| covered(s, CYAN, BLACK));
    let fresh = app.client.commit_acked(320, 480, YELLOW).unwrap();
    hidden(&mut app);
    active.unlock();
    app.expect(Event::Frame(fresh));
    server.call(|s| assert_eq!(pixel(s, 0, 170, 240), YELLOW));
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn outputless_lock_waits_for_coverage_and_rejects_invalid_peers() {
    run(
        "outputless_lock_waits_for_coverage_and_rejects_invalid_peers",
        delayed,
    );
}

fn delayed(runtime: &Path, server: &Server) {
    let page = server.call(|s| head(s, 0).1);
    let mut app = Client::configured(runtime, "Resizing", 320, 480);
    app.present(320, 480);
    app.sync();
    app.pending.clear();
    // Interrupt an outstanding resize exactly when its layout wait expires.
    // The newly committed desktop image must not satisfy lock coverage.
    server.at_deadline(
        move |s| s.workspace_layout(page, Mode::Master).unwrap(),
        |s| {
            s.input(RemoveOutput(1));
            s.input(RemoveOutput(0));
            assert!(s.request_lock());
        },
    );
    app.configure(640, 480);
    assert!(app.client.ack_configure());
    app.client.commit_acked(640, 480, RED).unwrap();
    let mut early = Locker::request(server);
    early.pending();
    server.call(|s| assert!(!s.lock_covered(), "outputless receipt"));
    early.early_unlock();
    hidden(&mut app);
    server.refresh(|s| {
        s.workspace_replug(0).unwrap();
    });
    server.call(|s| {
        assert!(s.lock_covered());
        assert_eq!(pixel(s, 0, 200, 240), BLACK);
    });
    hidden(&mut app);
    server.input(RemoveOutput(0));

    let mut locker = Locker::request(server);
    locker.pending();
    server.call(|s| {
        s.workspace_replug(0).unwrap();
        s.workspace_replug(1).unwrap();
    });
    locker.wait_locked();
    server.call(|s| covered(s, BLACK, BLACK));
    hidden(&mut app);
    let scaled = output(&mut app, (960, 720));
    locker.commit_before_ack(scaled);
    tap(server, 1);
    replug(server, &mut app, scaled, BLACK);
    hidden(&mut app);
}
