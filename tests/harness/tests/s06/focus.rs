use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use yambaru::TestInput::{Button, Key, Motion, RemoveOutput};
use yambaru_core::Placement;
use yambaru_core::layout::Mode;
use yambaru_harness::ClientEvent as Event;

use super::common::{BTN_LEFT, Client, isolated};
use super::{BLUE, GREEN, RED, Server, head, pixel, reset, server, window};

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn hidden_owner_and_explicit_clear() {
    isolated(
        "focus::hidden_owner_and_explicit_clear",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| focus(runtime, server)),
    );
}

fn focused_pair(app: &mut Client, time: u32) {
    app.sync();
    let mut events = app
        .pending
        .iter()
        .filter(|event| matches!(event, Event::KeyboardFocus(_) | Event::Key { .. }));
    assert_eq!(
        events.next(),
        Some(&Event::KeyboardFocus(true)),
        "{}: {:?}",
        app.name,
        app.pending
    );
    for (pressed, stamp) in [(true, time), (false, time + 1)] {
        assert!(
            matches!(events.next(), Some(Event::Key { key: 30, pressed: state, time, .. }) if *state == pressed && *time == stamp),
            "{}: {:?}",
            app.name,
            app.pending
        );
    }
    assert_eq!(events.next(), None);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn last_head_retires_focus_and_defers_redraw() {
    isolated(
        "focus::last_head_retires_focus_and_defers_redraw",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| outputless(runtime, server)),
    );
}

fn outputless(runtime: &Path, server: &Server) {
    let mut app = window(runtime, server, 0, "Panel", GREEN);
    app.expect(Event::KeyboardFocus(true));
    let (old, page) = server.call(|s| head(s, 0));
    reset(&mut app);
    let (frame, retirement) = server.at_deadline(
        move |s| s.workspace_layout(page, Mode::Master).unwrap(),
        |s| {
            let frame = s.workspace_frame().unwrap();
            // Only the first withdrawn global's five-second grace period
            // may wake the seat, not the layout frame due right now.
            let grace = Duration::from_secs(5);
            let earliest = Instant::now() + grace;
            s.input(RemoveOutput(1));
            let latest = Instant::now() + grace;
            s.input(RemoveOutput(0));
            assert!(s.dispatch().unwrap());
            assert_eq!(s.workspace_status(0), None);
            assert_eq!(s.workspace_status(1), None);
            assert_eq!(s.workspace_frame(), Some(frame));
            let retirement = s.deadline().unwrap();
            assert!((earliest..=latest).contains(&retirement));
            (frame, retirement)
        },
    );
    app.sync();
    assert!(
        app.pending.contains(&Event::KeyboardFocus(false)),
        "last head retained keyboard focus: {:?}",
        app.pending
    );
    let old_global = app
        .pending
        .iter()
        .find_map(|e| match e {
            Event::LeftOutput(id) => Some(*id),
            _ => None,
        })
        .expect("missing final output leave");
    app.expect(Event::GlobalRemoved(old_global));
    reset(&mut app);

    // With no display there is no background to click. Neither press may
    // clear pending focus recovery or leak a release to the new generation.
    server.input(Motion(250., 210., 1));
    server.input(Button(BTN_LEFT, true, 2));
    server.input(Key(31, true, 3));
    let callback = app.client.commit_acked(320, 480, BLUE).unwrap();
    app.sync();
    server.call(move |s| {
        assert!(s.dispatch().unwrap());
        assert_eq!(s.workspace_frame(), Some(frame));
        assert_eq!(s.deadline(), Some(retirement));
        assert!(retirement > Instant::now());
    });
    app.sync();
    assert!(
        !app.pending.iter().any(|e| matches!(
            e,
            Event::Frame(_) | Event::Key { .. } | Event::Button { .. } | Event::KeyboardFocus(_)
        )),
        "outputless delivery: {:?}",
        app.pending
    );

    let replacement = server.call(move |s| {
        let id = s.workspace_replug(0).unwrap();
        assert_ne!(id, old);
        assert_eq!(s.workspace_status(0), None);
        id
    });
    app.expect(Event::Frame(callback));
    assert_ne!(app.output(), old_global);
    server.call(move |s| {
        assert_eq!(head(s, 0), (replacement, page));
        assert_eq!(pixel(s, 0, 420, 200), BLUE);
        assert_eq!(s.workspace_status(1), None);
    });
    server.input(Motion(260., 210., 4));
    server.input(Button(BTN_LEFT, false, 5));
    server.input(Key(31, false, 6));
    server.input(Key(30, true, 7));
    server.input(Key(30, false, 8));
    focused_pair(&mut app, 7);
    assert!(!app.pending.contains(&Event::Frame(callback)));
    server.input(Button(BTN_LEFT, true, 9));
    app.left_button(true, 9);
    server.input(Button(BTN_LEFT, false, 10));
    app.left_button(false, 10);
    app.sync();
    assert!(
        !app.pending
            .iter()
            .any(|e| matches!(e, Event::Button { .. })),
        "{:?}",
        app.pending
    );
}

fn focus(runtime: &Path, server: &Server) {
    let mut survivor = window(runtime, server, 0, "Survivor", GREEN);
    survivor.expect(Event::KeyboardFocus(true));
    let mut latest = window(runtime, server, 0, "Latest", RED);
    survivor.expect(Event::KeyboardFocus(false));
    latest.expect(Event::KeyboardFocus(true));
    reset(&mut survivor);
    reset(&mut latest);
    server.refresh(|s| {
        let (_, workspace) = head(s, 0);
        let window = s
            .workspace_scene()
            .unwrap()
            .desktop()
            .focused(workspace)
            .unwrap();
        s.workspace_hide(Placement { window, workspace }).unwrap();
        // The old frame is still on screen, but its owner is no longer
        // eligible. Its release must not reach the newly focused survivor.
        s.input(Key(31, true, 0));
    });
    server.input(Key(31, false, 0));
    latest.expect(Event::KeyboardFocus(false));
    server.call(|s| {
        assert_eq!(pixel(s, 0, 100, 120), GREEN);
        assert_ne!(pixel(s, 0, 530, 120), RED);
    });
    server.input(Key(30, true, 1));
    server.input(Key(30, false, 2));
    focused_pair(&mut survivor, 1);

    // Background focus loss is intentional. A fresh visible frame alone
    // must not restore the same client or hand it another key sequence.
    reset(&mut survivor);
    server.input(Motion(530., 120., 3));
    server.input(Button(BTN_LEFT, true, 4));
    server.input(Button(BTN_LEFT, false, 5));
    survivor.expect(Event::KeyboardFocus(false));
    survivor.present(320, 480);
    server.input(Key(30, true, 6));
    server.input(Key(30, false, 7));
    for app in [&mut latest, &mut survivor] {
        app.sync();
        assert!(
            !app.pending.iter().any(|e| matches!(
                e,
                Event::KeyboardFocus(true) | Event::Key { .. } | Event::Button { .. }
            )),
            "unexpected focus or input on {}: {:?}",
            app.name,
            app.pending
        );
    }
}
