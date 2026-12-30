use std::path::Path;
use std::process::Command;

use smithay::backend::input::{Axis, AxisSource};
use smithay::input::pointer::AxisFrame;
use yambaru::TestInput::{Button, Key, Motion, RemoveOutput};
use yambaru_harness::{ClientEvent as Event, Surface};
use yambaru_wayland::WorkspaceMode;
use yambaru_wayland::native::{Event as Input, Gesture, Phase};

use super::common::{BTN_LEFT, Client, isolated};
use super::{
    BLUE, GREEN, Pages, RED, Server, end, frame, gesture, pixel, reset, send, server, status,
    window,
};

mod jumps;
mod touch;

const SUPER: u32 = 125;
const O: u32 = 24;
pub(super) const ESC: u32 = 1;
const ENTER: u32 = 28;

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn select_and_unplug() {
    isolated(
        "overview::select_and_unplug",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| overview(runtime, server)),
    );
}

const PAD_A: u64 = 5;
const PAD_B: u64 = 8;

fn finger(device: u64, time: u32, dy: f64) -> Input {
    Input::Axis {
        device,
        frame: AxisFrame::new(time)
            .source(AxisSource::Finger)
            .value(Axis::Vertical, dy),
    }
}

pub(super) fn wheel(time: u32, dy: f64) -> Input {
    Input::Axis {
        device: 11,
        frame: AxisFrame::new(time)
            .source(AxisSource::Wheel)
            .value(Axis::Vertical, dy),
    }
}

fn stop(device: u64, time: u32) -> Input {
    Input::Axis {
        device,
        frame: AxisFrame::new(time)
            .source(AxisSource::Finger)
            .stop(Axis::Vertical),
    }
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn finger_streams_keep_their_owner() {
    isolated(
        "overview::finger_streams_keep_their_owner",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| streams(runtime, server)),
    );
}

fn streams(runtime: &Path, server: &Server) {
    let mut app = window(runtime, server, 0, "Panel", GREEN);
    let start = status(server, 0);
    server.input(Motion(110., 120., 1));
    // A client-owned sequence must retain its terminal stop. The shortcut
    // cannot enter the shell in the middle of that stream.
    send(server, [finger(PAD_A, 2, 9.)]);
    app.expect(Event::VerticalAxis { time: 2, value: 9. });
    server.input(Key(SUPER, true, 3));
    server.input(Key(O, true, 4));
    server.input(Key(O, false, 5));
    server.input(Key(SUPER, false, 6));
    server.refresh(|s| s.input(Motion(110., 121., 7)));
    assert_eq!(status(server, 0), start);
    send(server, [stop(PAD_A, 8)]);
    app.expect(Event::VerticalStop(8));
    reset(&mut app);

    shortcut(server, 9);
    send(server, [finger(PAD_A, 13, 12.), finger(PAD_B, 14, 12.)]);
    server.refresh(|s| s.input(Key(ESC, true, 15)));
    server.input(Key(ESC, false, 16));
    assert_eq!(status(server, 0), start);
    // B's stop does not end A's shell-owned stream, but an independent
    // subsequent sequence from B is already free to reach the client.
    send(
        server,
        [
            stop(PAD_B, 17),
            finger(PAD_A, 18, 6.),
            finger(PAD_B, 19, 8.),
            stop(PAD_B, 20),
            stop(PAD_A, 21),
            finger(PAD_A, 22, 5.),
            stop(PAD_A, 23),
        ],
    );
    scrolls(&mut app, [(19, 8.), (22, 5.)]);
    keys(&mut app, &[(SUPER, true), (SUPER, false)]);

    // Retiring the final output cancels the overview, not the physical pad.
    // Its unfinished stream must not reach the client after replug.
    server.refresh(|s| s.input(RemoveOutput(1)));
    reset(&mut app);
    shortcut(server, 24);
    send(server, [finger(PAD_A, 28, 8.)]);
    server.input(RemoveOutput(0));
    server.call(|s| assert_eq!(s.workspace_status(0), None));
    server.refresh(|s| {
        s.workspace_replug(0).unwrap();
    });
    assert_eq!(status(server, 0).mode, WorkspaceMode::Idle);
    server.input(Motion(112., 122., 29));
    send(
        server,
        [
            finger(PAD_A, 30, 14.),
            finger(PAD_B, 31, 3.),
            stop(PAD_B, 32),
            stop(PAD_A, 33),
            finger(PAD_A, 34, 7.),
            stop(PAD_A, 35),
        ],
    );
    scrolls(&mut app, [(31, 3.), (34, 7.)]);
    keys(&mut app, &[(SUPER, true), (SUPER, false)]);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn retired_client_stream_and_dark_start() {
    isolated(
        "overview::retired_client_stream_and_dark_start",
        |_, exe| Command::new(exe),
        |runtime| {
            server::run(runtime, |server| {
                const PAD_C: u64 = 17;
                server.refresh(|s| s.input(RemoveOutput(1)));
                let mut app = window(runtime, server, 0, "Panel", GREEN);
                server.input(Motion(110., 120., 1));
                send(server, [finger(PAD_A, 2, 8.)]);
                app.expect(Event::VerticalAxis { time: 2, value: 8. });
                reset(&mut app);
                server.input(RemoveOutput(0));
                server.call(|s| assert_eq!(s.workspace_status(0), None));
                stopped_before_leave(&mut app, 1);
                // A was client-owned and B started without any display. Neither
                // may resume as a new client stream on the replacement output.
                send(server, [finger(PAD_A, 3, 5.), finger(PAD_B, 4, 4.)]);
                server.refresh(|s| {
                    s.workspace_replug(0).unwrap();
                });
                server.input(Motion(112., 122., 5));
                send(
                    server,
                    [
                        finger(PAD_A, 6, 14.),
                        finger(PAD_B, 7, 3.),
                        finger(PAD_C, 8, 4.),
                        stop(PAD_C, 9),
                        stop(PAD_A, 10),
                        stop(PAD_B, 11),
                        finger(PAD_A, 12, 6.),
                        stop(PAD_A, 13),
                        finger(PAD_B, 14, 9.),
                        stop(PAD_B, 15),
                    ],
                );
                scrolls(&mut app, [(8, 4.), (12, 6.), (14, 9.)]);

                // Only the pointer focus that received the delta owns its
                // terminal stop. Re-entering the very same surface creates a
                // new focus lifetime and cannot resume the held pad either.
                let mut peer = window(runtime, server, 0, "Peer", RED);
                server.input(Motion(110., 120., 16));
                reset(&mut peer);
                reset(&mut app);
                send(server, [finger(PAD_A, 17, 8.)]);
                app.expect(Event::VerticalAxis {
                    time: 17,
                    value: 8.,
                });
                server.input(Motion(440., 120., 18));
                peer.expect(Event::PointerFocus(Some(Surface::Toplevel)));
                server.input(Motion(110., 120., 19));
                app.expect(Event::PointerFocus(Some(Surface::Toplevel)));
                send(server, [finger(PAD_A, 20, 6.)]);
                server.input(Motion(440., 120., 21));
                peer.expect(Event::PointerFocus(None));
                peer.expect(Event::PointerFocus(Some(Surface::Toplevel)));
                server.input(RemoveOutput(0));
                peer.expect(Event::PointerFocus(None));
                scrolls(&mut peer, []);
                stopped_before_leave(&mut app, 2);
            })
        },
    );
}

fn stopped_before_leave(app: &mut Client, leaves: usize) {
    app.sync();
    let mut retirement = app.pending.iter().filter(|event| {
        matches!(
            event,
            Event::VerticalStop(_) | Event::VerticalAxis { .. } | Event::PointerFocus(None)
        )
    });
    assert!(
        matches!(retirement.next(), Some(Event::VerticalStop(_))),
        "{:?}",
        app.pending
    );
    for _ in 0..leaves {
        assert_eq!(retirement.next(), Some(&Event::PointerFocus(None)));
    }
    assert_eq!(retirement.next(), None);
    app.pending.clear();
}

fn scrolls(app: &mut Client, expected: impl IntoIterator<Item = (u32, f64)>) {
    app.sync();
    let mut axes = app
        .pending
        .iter()
        .filter(|event| matches!(event, Event::VerticalAxis { .. } | Event::VerticalStop(_)));
    for (time, value) in expected {
        assert_eq!(
            axes.next(),
            Some(&Event::VerticalAxis { time, value }),
            "{:?}",
            app.pending
        );
        assert_eq!(axes.next(), Some(&Event::VerticalStop(time + 1)));
    }
    assert_eq!(axes.next(), None);
    app.pending
        .retain(|event| !matches!(event, Event::VerticalAxis { .. } | Event::VerticalStop(_)));
}

pub(super) fn shortcut(server: &Server, time: u32) {
    server.input(Key(SUPER, true, time));
    server.refresh(move |s| s.input(Key(O, true, time + 1)));
    server.input(Key(O, false, time + 2));
    server.input(Key(SUPER, false, time + 3));
    assert_eq!(status(server, 0).mode, WorkspaceMode::Overview);
}

fn pinch(server: &Server, time: u32) {
    let update = Phase::Update {
        delta: (0., 0.),
        scale: 0.75,
        rotation: 0.,
    };
    frame(
        server,
        [Phase::Begin, update, end(false)]
            .into_iter()
            .enumerate()
            .map(move |(index, phase)| gesture(7, Gesture::Pinch, phase, time + index as u32)),
    );
    assert_eq!(status(server, 1).mode, WorkspaceMode::Overview);
}

fn keys(client: &mut Client, expected: &[(u32, bool)]) {
    client.sync();
    let pressed = client.pending.iter().filter_map(|event| match event {
        Event::Key { key, pressed, .. } => Some((*key, *pressed)),
        Event::EnterKey(_)
        | Event::Button { .. }
        | Event::VerticalAxis { .. }
        | Event::VerticalStop(_) => {
            panic!("{} received shell input: {event:?}", client.name)
        }
        _ => None,
    });
    assert!(
        pressed.eq(expected.iter().copied()),
        "{} expected {expected:?}, got {:?}",
        client.name,
        client.pending
    );
}

fn overview(runtime: &Path, server: &Server) {
    let _left = window(runtime, server, 0, "Left", RED);
    let mut fallback = window(runtime, server, 0, "Right", BLUE);
    let mut pages = Pages::new(runtime, server, 1);
    let panel = status(server, 0);
    reset(&mut fallback);
    let normal = || server.call(|s| pixel(s, 1, 150, 300));
    assert_eq!(normal(), RED);
    server.input(Motion(742., 168., 1));
    server.input(Key(SUPER, true, 2));
    server.refresh(|s| s.input(Key(O, true, 3)));
    assert_eq!(status(server, 1).mode, WorkspaceMode::Overview);
    // Physical samples inside the left half of each 192×144 logical card.
    // The selected row stays centered and the highlight moves with selection.
    let border = server.call(|s| {
        assert_eq!(pixel(s, 1, 390, 360), RED);
        assert_eq!(pixel(s, 1, 390, 600), GREEN);
        assert_ne!(pixel(s, 1, 333, 360), pixel(s, 1, 333, 600));
        pixel(s, 1, 333, 360)
    });
    // Force a cursor redraw to observe a wheel tick on its own. It must not
    // browse the overview or reach the client under the pointer.
    server.refresh(|s| {
        s.workspace_input(wheel(4, 48.));
        s.input(Motion(742., 169., 4));
    });
    server.call(|s| assert_eq!(pixel(s, 1, 390, 360), RED));
    pages.passive();
    frame(server, [finger(PAD_A, 4, 48.), stop(PAD_A, 5)]);
    server.call(move |s| {
        assert_eq!(pixel(s, 1, 390, 120), RED);
        assert_eq!(pixel(s, 1, 390, 360), GREEN);
        assert_eq!(pixel(s, 1, 333, 360), border);
        // The dynamic empty tail is a marked target, not a stale thumbnail.
        assert_ne!(pixel(s, 1, 480, 600), pixel(s, 1, 390, 600));
        assert_eq!(pixel(s, 0, 530, 200), BLUE);
    });
    pages.passive();
    server.refresh(|s| s.input(Key(ESC, true, 6)));
    server.input(Key(ESC, false, 7));
    server.input(Key(O, false, 8));
    server.input(Key(SUPER, false, 9));
    assert_eq!(normal(), RED);
    assert_eq!(status(server, 1), pages.start);
    keys(&mut pages.red, &[(SUPER, true), (SUPER, false)]);
    keys(&mut pages.green, &[]);
    reset(&mut pages.red);
    reset(&mut pages.green);

    pinch(server, 10);
    frame(server, [finger(PAD_A, 13, 48.)]);
    server.input(Key(30, true, 14));
    server.refresh(|s| s.input(Key(ENTER, true, 15)));
    server.input(Key(ENTER, false, 16));
    server.input(Key(30, false, 17));
    // Closing overview must not hand off a half-completed finger stream.
    send(server, [finger(PAD_A, 18, 8.), stop(PAD_A, 19)]);
    assert_eq!(normal(), GREEN);
    assert_eq!(status(server, 1), pages.switched());
    keys(&mut pages.red, &[]);
    keys(&mut pages.green, &[]);
    send(
        server,
        [wheel(20, 10.), finger(PAD_A, 21, 4.), stop(PAD_A, 22)],
    );
    pages.green.expect(Event::VerticalAxis {
        time: 20,
        value: 10.,
    });
    pages.green.expect(Event::VerticalAxis {
        time: 21,
        value: 4.,
    });
    pages.green.expect(Event::VerticalStop(22));

    // Hit the actual previous card, then release after the new frame has
    // become interactive, directly over the restored red client.
    pinch(server, 23);
    server.input(Motion(910., 80., 26));
    server.refresh(|s| s.input(Button(BTN_LEFT, true, 27)));
    assert_eq!(normal(), RED);
    let selected = status(server, 1);
    assert_eq!(
        (selected.slot, selected.generation),
        (pages.first.slot(), pages.first.generation())
    );
    assert_eq!(selected.switches, pages.start.switches + 2);
    server.input(Button(BTN_LEFT, false, 28));
    keys(&mut pages.red, &[]);
    keys(&mut pages.green, &[]);
    assert_eq!(status(server, 0), panel);

    // Removing the overview's output cancels the mode. No old card may
    // receive the click at the newly clamped cursor on the surviving head.
    pinch(server, 29);
    reset(&mut fallback);
    server.refresh(|s| s.input(RemoveOutput(1)));
    server.call(|s| assert_eq!(s.workspace_status(1), None));
    fallback.expect(Event::PointerFocus(Some(Surface::Toplevel)));
    server.input(Button(BTN_LEFT, true, 32));
    fallback.left_button(true, 32);
    server.input(Button(BTN_LEFT, false, 33));
    fallback.left_button(false, 33);
    keys(&mut pages.red, &[]);
    keys(&mut pages.green, &[]);
    assert_eq!(status(server, 0), panel);
}
