use std::path::Path;
use std::time::{Duration, Instant};

use yambaru::TestInput::{Button, Motion, RemoveOutput};
use yambaru_wayland::{SceneProfile, Session, Style, Timing};

use super::{advance, half, owner, rect, scene};
use crate::{BLUE, BTN_LEFT, Client, Event, GREEN, RED, Server, attach, pixel, reset, run, window};

fn profile(timing: Timing) -> SceneProfile {
    SceneProfile {
        timing,
        style: Style {
            shadow: 12,
            shadow_alpha: 192,
            inactive_dim: 0,
            ..Style::default()
        },
    }
}

fn idle(server: &Server, retirement: Option<Instant>) {
    let frame = server.call(move |s| {
        let frame = s.workspace_frame().unwrap();
        assert_eq!(s.deadline(), retirement);
        s.workspace_time(Duration::from_secs(5)).unwrap();
        frame
    });
    server.call(move |s| {
        assert_eq!(s.deadline(), retirement);
        assert_eq!(s.workspace_frame(), Some(frame));
    });
}

// Both sides of a move (including shadow) must be damaged. An unrelated
// right gutter must not be invalidated by a bounded change on the left.
fn damage(s: &Session, output: usize, samples: &[i64]) {
    let (width, height) = [(640, 480), (960, 720)][output];
    let regions = s.workspace_damage(output).unwrap();
    for r in regions {
        assert!(0 <= r.left && r.left < r.right && r.right <= width, "{r:?}");
        assert!(
            0 <= r.top && r.top < r.bottom && r.bottom <= height,
            "{r:?}"
        );
    }
    let covers = |x| {
        regions
            .iter()
            .any(|r| r.left <= x && x < r.right && r.top <= height / 2 && height / 2 < r.bottom)
    };
    for &x in samples {
        assert!(covers(x), "x={x} missing from {regions:?}");
    }
    assert!(!covers(width - 1), "unrelated gutter in {regions:?}");
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn reverse_from_displayed_pose_then_reduce() {
    run(
        "scene::motion::reverse_from_displayed_pose_then_reduce",
        reverse,
    );
}

fn reverse(runtime: &Path, server: &Server) {
    scene(server, profile(Timing::new(0, 200, 0, 0, 0).unwrap()));
    let mut app = window(runtime, server, 1, "Slide", RED);
    app.expect(Event::KeyboardFocus(true));
    attach(&mut app, 320, RED);
    reset(&mut app);
    let place = server.call(|s| owner(s, 1));
    let slide = move |x| {
        server.refresh(move |s| {
            s.workspace_float(place, Some(rect(x, 0, 320, 480)))
                .unwrap()
        })
    };
    slide(240);
    let untouched = server.call(|s| s.workspace_damage(0).unwrap().to_vec());
    server.refresh(|s| {
        assert_eq!(s.workspace_scene_active(1), Some(true));
        s.workspace_time(Duration::from_millis(100)).unwrap();
        // Clock intent is not permission to sample the queued transform.
        assert_eq!(pixel(s, 1, 90, 360), RED);
        assert_ne!(pixel(s, 1, 600, 360), RED);
    });
    let pose = |x: usize| {
        server.call(move |s| {
            assert_eq!(pixel(s, 1, x - 20, 360), pixel(s, 1, 930, 360));
            assert_eq!(pixel(s, 1, x, 360), [0x80, 0xb5, 0xff]);
            assert_eq!(pixel(s, 1, x + 3, 360), RED);
            assert_eq!(pixel(s, 1, x + 476, 360), RED);
            assert_eq!(pixel(s, 1, x + 479, 360), [0x80, 0xb5, 0xff]);
        })
    };
    pose(180);
    server.call(move |s| {
        damage(s, 1, &[0, 90, 600, 672]);
        assert_eq!(s.workspace_scene_active(0), Some(false));
        assert_eq!(s.workspace_damage(0).unwrap(), untouched);
    });
    // At 100ms the displayed origin is 120 logical pixels. Reverse to 40
    // from there, not from either endpoint of the abandoned transition.
    slide(40);
    pose(180);
    advance(server, 200);
    pose(120);
    server.call(|s| damage(s, 1, &[108, 672]));
    advance(server, 300);
    pose(60);
    server.call(|s| assert_eq!(s.workspace_scene_active(1), Some(false)));
    slide(240);
    advance(server, 400);
    pose(210);
    server.refresh(|s| s.set_workspace_scene(profile(Timing::REDUCED)).unwrap());
    pose(360);
    server.call(|s| assert_eq!(s.workspace_scene_active(1), Some(false)));
    app.sync();
    assert!(
        !app.pending
            .iter()
            .any(|event| matches!(event, Event::Configure { .. } | Event::PreferredScale(_))),
        "{:?}",
        app.pending
    );
    idle(server, None);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn exit_uses_released_last_frame_and_clears_its_shadow() {
    run(
        "scene::motion::exit_uses_released_last_frame_and_clears_its_shadow",
        exit,
    );
}

fn exit(runtime: &Path, server: &Server) {
    scene(server, profile(Timing::REDUCED));
    let mut witness = window(runtime, server, 1, "Survivor", GREEN);
    let backdrop = server.call(|s| {
        s.set_workspace_scene(profile(Timing::new(200, 0, 0, 200, 0).unwrap()))
            .unwrap();
        s.workspace_open_on(0).unwrap();
        pixel(s, 0, 160, 240)
    });
    let mut app = Client::configured(runtime, "Exiting", 320, 480);
    assert!(app.client.ack_configure());
    let initial = app.client.commit_acked(320, 480, RED).unwrap();
    app.sync();
    // The first frame at zero coverage is not a visible client presentation.
    attach(&mut witness, 320, GREEN);
    app.sync();
    assert!(!app.pending.contains(&Event::Frame(initial)));
    server.call(move |s| {
        for x in [0, 160, 323] {
            assert_eq!(pixel(s, 0, x, 240), backdrop, "zero-coverage paint at {x}");
        }
        assert_eq!(s.workspace_scene_active(0), Some(true));
    });
    // A newly visible surface cannot inherit either half of a press on
    // the empty desktop. A fresh press at the same point must reach it.
    // Keep the cursor clear of the center and edge readbacks.
    server.input(Motion(60., 120., 1));
    server.input(Button(BTN_LEFT, true, 2));
    advance(server, 100);
    app.expect(Event::Frame(initial));
    app.expect(Event::PreferredScale(120));
    server.call(move |s| half(pixel(s, 0, 160, 240), RED, backdrop));
    server.input(Button(BTN_LEFT, false, 3));
    for client in [&mut app, &mut witness] {
        client.sync();
        assert!(
            !client
                .pending
                .iter()
                .any(|e| matches!(e, Event::Button { .. })),
            "{:?}",
            client.pending
        );
    }
    for (down, time) in [(true, 4), (false, 5)] {
        server.input(Button(BTN_LEFT, down, time));
        app.left_button(down, time);
    }
    advance(server, 200);
    server.call(|s| assert_eq!(pixel(s, 0, 160, 240), RED));
    let last = app.client.commit_acked(320, 480, BLUE).unwrap();
    app.expect(Event::Frame(last));
    let id = server.call(|s| {
        assert_eq!(pixel(s, 0, 160, 240), BLUE);
        owner(s, 0).window
    });
    app.pending.extend(app.client.close().unwrap());
    let released = app
        .pending
        .iter()
        .filter(|event| matches!(event, Event::Released(_)));
    assert!(
        released.eq([&Event::Released(initial), &Event::Released(last)]),
        "{:?}",
        app.pending
    );
    // The client and both buffer leases are gone before any time advances.
    attach(&mut witness, 320, GREEN);
    server.call(move |s| {
        assert!(s.workspace_surface(id).is_none());
        assert_eq!(s.workspace_scene_active(0), Some(true));
        assert_eq!(pixel(s, 0, 160, 240), BLUE);
        assert_ne!(pixel(s, 0, 323, 240), backdrop);
    });
    advance(server, 300);
    server.call(move |s| half(pixel(s, 0, 160, 240), BLUE, backdrop));
    advance(server, 400);
    server.call(move |s| {
        damage(s, 0, &[0, 160, 327]);
        assert_eq!(s.workspace_scene_active(0), Some(false));
        for x in [0, 160, 319, 323, 327] {
            assert_eq!(pixel(s, 0, x, 240), backdrop, "trail at {x}");
        }
        assert_eq!(pixel(s, 1, 180, 300), GREEN);
    });
    idle(server, None);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn delayed_resize_and_loss_of_the_animating_output() {
    run(
        "scene::motion::delayed_resize_and_loss_of_the_animating_output",
        resize,
    );
}

fn resize(runtime: &Path, server: &Server) {
    scene(server, profile(Timing::new(0, 0, 200, 0, 0).unwrap()));
    let mut peer = window(runtime, server, 0, "Surviving", GREEN);
    let mut app = window(runtime, server, 1, "Resizing", RED);
    let place = server.call(|s| owner(s, 1));
    reset(&mut app);
    server.refresh(move |s| {
        s.workspace_float(place, Some(rect(160, 120, 160, 240)))
            .unwrap()
    });
    app.configure(160, 240);
    // Both endpoints and the interpolated slot have the same aspect ratio.
    // Only the final logical size is sent. Keep the old red attachment live.
    advance(server, 100);
    server.call(|s| {
        assert_eq!(s.workspace_scene_active(1), Some(true));
        assert_eq!(pixel(s, 1, 120, 360), [0x80, 0xb5, 0xff]);
        assert_eq!(pixel(s, 1, 130, 360), RED);
        assert_ne!(pixel(s, 1, 90, 360), RED);
    });
    assert!(app.client.ack_configure());
    let updated = app.client.commit_acked(160, 240, BLUE).unwrap();
    app.expect(Event::Frame(updated));
    server.call(|s| assert_eq!(pixel(s, 1, 130, 360), BLUE));
    app.sync();
    assert!(
        !app.pending
            .iter()
            .any(|e| matches!(e, Event::Configure { .. })),
        "{:?}",
        app.pending
    );
    // Removing a wl_output arms a real registry cleanup timer. Advancing
    // manual scene time must neither displace it nor wake the survivor.
    let grace = Duration::from_secs(5);
    let earliest = Instant::now() + grace;
    server.refresh(|s| s.input(RemoveOutput(1)));
    let latest = Instant::now() + grace;
    attach(&mut peer, 320, GREEN);
    let retirement = server.call(move |s| {
        assert_eq!(s.workspace_scene_active(1), None);
        assert_eq!(s.workspace_damage(1), None);
        assert_eq!(s.workspace_pixel(1, 130, 360), None);
        assert_eq!(pixel(s, 0, 160, 240), GREEN);
        let deadline = s.deadline().expect("withdrawn output still bindable");
        assert!((earliest..=latest).contains(&deadline));
        deadline
    });
    idle(server, Some(retirement));
}
