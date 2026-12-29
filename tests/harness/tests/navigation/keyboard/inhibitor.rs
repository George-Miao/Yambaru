use std::path::Path;

use yambaru::TestInput::{Key, Motion};
use yambaru_wayland::WorkspaceMode;

use super::{Client, Event, GREEN, RED, SHIFT, SUPER, Server, click, keys, pair, run, tap, window};
use crate::status;

const ESC: u32 = 1;
const O: u32 = 24;
const F12: u32 = 88;

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn recovery_is_exact_and_focus_scoped() {
    run(
        "keyboard::inhibitor::recovery_is_exact_and_focus_scoped",
        recovery,
    );
}

fn inhibition(app: &mut Client, expected: &[bool]) {
    app.sync();
    let states = app.pending.iter().filter_map(|event| match *event {
        Event::ShortcutsInhibited(active) => Some(active),
        _ => None,
    });
    assert!(
        states.eq(expected.iter().copied()),
        "expected {expected:?}: {:?}",
        app.pending
    );
    app.pending
        .retain(|event| !matches!(event, Event::ShortcutsInhibited(_)));
}

fn overview(server: &Server, app: &mut Client, time: u32) {
    let normal = status(server, 0);
    server.input(Key(SUPER, true, time));
    server.refresh(move |s| s.input(Key(O, true, time + 1)));
    assert_eq!(status(server, 0).mode, WorkspaceMode::Overview);
    server.input(Key(SUPER, false, time + 2));
    server.refresh(move |s| s.input(Key(ESC, true, time + 3)));
    server.input(Key(ESC, false, time + 4));
    // Even when a new owner is eligible, the overview press owns this up.
    server.input(Key(O, false, time + 5));
    assert_eq!(status(server, 0), normal);
    keys(app, &[(SUPER, true, time), (SUPER, false, time + 2)]);
}

fn recovery(runtime: &Path, server: &Server) {
    let mut peer = window(runtime, server, 0, "Peer", RED);
    peer.expect(Event::KeyboardFocus(true));
    let mut app = window(runtime, server, 0, "Inhibitor", GREEN);
    peer.expect(Event::KeyboardFocus(false));
    app.expect(Event::KeyboardFocus(true));
    server.input(Motion(480., 240., 1));
    let original = status(server, 0);
    app.client.inhibit_shortcuts().unwrap();
    inhibition(&mut app, &[true]);
    tap(server, F12, 2);
    pair(&mut app, F12, 2);
    server.input(Key(SUPER, true, 4));
    server.input(Key(SHIFT, true, 5));
    tap(server, ESC, 6);
    server.input(Key(SHIFT, false, 8));
    server.input(Key(O, true, 9));
    keys(
        &mut app,
        &[
            (SUPER, true, 4),
            (SHIFT, true, 5),
            (ESC, true, 6),
            (ESC, false, 7),
            (SHIFT, false, 8),
            (O, true, 9),
        ],
    );
    inhibition(&mut app, &[]);
    assert_eq!(status(server, 0), original);

    // Recover with O still held. Release the modifier first: neither edge
    // of Escape belongs to the app, but the earlier O must be balanced.
    server.input(Key(ESC, true, 10));
    inhibition(&mut app, &[false]);
    // Recreating the object cannot defeat recovery while focus stays put.
    app.client.release_shortcuts().unwrap();
    app.client.inhibit_shortcuts().unwrap();
    inhibition(&mut app, &[]);
    server.input(Key(SUPER, false, 11));
    server.input(Key(ESC, false, 12));
    server.input(Key(O, false, 13));
    keys(&mut app, &[(SUPER, false, 11), (O, false, 13)]);
    overview(server, &mut app, 14);
    inhibition(&mut app, &[]);

    click(server, 160., 20);
    app.expect(Event::KeyboardFocus(false));
    peer.expect(Event::KeyboardFocus(true));
    overview(server, &mut peer, 23);
    click(server, 480., 29);
    peer.expect(Event::KeyboardFocus(false));
    app.expect(Event::KeyboardFocus(true));
    inhibition(&mut app, &[true]);
    tap(server, F12, 32);
    pair(&mut app, F12, 32);

    // Ordinary focus loss deactivates implicitly, not via a spurious
    // compositor-initiated inactive announcement. A new enter reacquires.
    click(server, 160., 34);
    app.expect(Event::KeyboardFocus(false));
    peer.expect(Event::KeyboardFocus(true));
    inhibition(&mut app, &[]);
    overview(server, &mut peer, 37);
    click(server, 480., 43);
    app.expect(Event::KeyboardFocus(true));
    inhibition(&mut app, &[true]);
    app.client.release_shortcuts().unwrap();
    inhibition(&mut app, &[]);
    overview(server, &mut app, 46);
    keys(&mut peer, &[]);
}
