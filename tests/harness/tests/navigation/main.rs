//! Opt-in workspace interactions on two headless outputs with independent XDG
//! connections. Input follows the native seat; observations come from
//! the published frames, hit testing and the clients' actual protocol queues.

use std::path::Path;
use std::process::Command;

use common::{BTN_LEFT, Client, isolated};
use server::{Server, attach, head, pixel};
use yambaru::TestInput::{Button, Motion};
use yambaru_core::WorkspaceId;
use yambaru_harness::ClientEvent as Event;
use yambaru_wayland::native::{Event as Input, Gesture, Owner, Phase};
use yambaru_wayland::{WorkspaceMode, WorkspaceStatus};

mod activation;
mod budget;
#[path = "../support/common.rs"]
mod common;
mod constraints;
mod drag;
mod focus;
mod ime;
mod keyboard;
mod modal;
mod overview;
mod scene;
#[path = "../support/server.rs"]
mod server;
mod tablet;
mod touch;
mod vertical;

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];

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
    name: &'static str,
    color: [u8; 3],
) -> Client {
    server.call(move |s| s.workspace_open_on(output).unwrap());
    map(Client::configured(runtime, name, 320, 480), output, color)
}

fn map(mut client: Client, output: usize, color: [u8; 3]) -> Client {
    assert!(client.client.ack_configure());
    attach(&mut client, 320, color);
    let global = client.output();
    client.expect(Event::OutputScale(global, if output == 0 { 1 } else { 2 }));
    client.expect(Event::PreferredScale(if output == 0 { 120 } else { 180 }));
    client
}

struct Pages {
    first: WorkspaceId,
    second: WorkspaceId,
    start: WorkspaceStatus,
    red: Client,
    green: Client,
}

impl Pages {
    fn new(runtime: &Path, server: &Server, output: usize) -> Self {
        let mut red = window(runtime, server, output, "First", RED);
        let (first, second) = server.call(move |s| {
            let (id, first) = head(s, output);
            let pages = s.workspace_scene().unwrap().desktop().list(id).unwrap();
            (first, *pages.last().unwrap())
        });
        assert_ne!(first, second);
        server.refresh(move |s| s.workspace_activate(second).unwrap());
        let mut green = window(runtime, server, output, "Second", GREEN);
        server.refresh(move |s| s.workspace_activate(first).unwrap());
        let start = status(server, output);
        assert_eq!(
            (start.slot, start.generation),
            (first.slot(), first.generation())
        );
        reset(&mut red);
        reset(&mut green);
        Self {
            first,
            second,
            start,
            red,
            green,
        }
    }

    fn switched(&self) -> WorkspaceStatus {
        WorkspaceStatus {
            slot: self.second.slot(),
            generation: self.second.generation(),
            switches: self.start.switches + 1,
            ..self.start
        }
    }

    fn passive(&mut self) {
        for client in [&mut self.red, &mut self.green] {
            client.sync();
            assert!(
                !client.pending.iter().any(|event| matches!(
                    event,
                    Event::Configure { .. }
                        | Event::PreferredScale(_)
                        | Event::EnteredOutput(_)
                        | Event::LeftOutput(_)
                        | Event::KeyboardFocus(_)
                        | Event::Frame(_)
                )),
                "speculative feedback to {}: {:?}",
                client.name,
                client.pending
            );
        }
    }
}

fn reset(client: &mut Client) {
    client.sync();
    client.pending.clear();
}

fn status(server: &Server, head: usize) -> WorkspaceStatus {
    server.call(move |s| s.workspace_status(head).unwrap())
}

fn gesture(device: u64, kind: Gesture, phase: Phase, time: u32) -> Input {
    Input::Gesture {
        device,
        kind,
        phase,
        fingers: 4,
        time,
        owner: Owner::Navigation,
    }
}

fn swipe(device: u64, phase: Phase, time: u32) -> Input {
    gesture(device, Gesture::Swipe, phase, time)
}

fn delta(x: f64, y: f64) -> Phase {
    Phase::Update {
        delta: (x, y),
        scale: 1.,
        rotation: 0.,
    }
}

fn end(cancelled: bool) -> Phase {
    Phase::End { cancelled }
}

fn send(server: &Server, inputs: impl IntoIterator<Item = Input> + Send + 'static) {
    server.call(move |s| {
        for input in inputs {
            s.workspace_input(input);
        }
    });
}

fn frame(server: &Server, inputs: impl IntoIterator<Item = Input> + Send + 'static) {
    server.refresh(move |s| {
        for input in inputs {
            s.workspace_input(input);
        }
    });
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn centered_pan_tracks_the_displayed_edge() {
    isolated(
        "centered_pan_tracks_the_displayed_edge",
        |_, exe| Command::new(exe),
        |runtime| {
            server::run(runtime, |server| {
                let _columns = [("Left", RED), ("Middle", GREEN), ("Right", BLUE)]
                    .map(|(name, color)| window(runtime, server, 0, name, color));
                server.input(Motion(240., 270., 1));
                let edge = |x: usize| {
                    server.call(move |s| {
                        assert_eq!(pixel(s, 0, x - 1, 160), GREEN);
                        assert_eq!(pixel(s, 0, x, 160), BLUE);
                    });
                };
                // The focused last column is centered. Track from that exact
                // position and reverse across its padded trailing boundary.
                edge(160);
                frame(
                    server,
                    [swipe(1, Phase::Begin, 2), swipe(1, delta(20., 0.), 3)],
                );
                edge(180);
                frame(server, [swipe(1, delta(-40., 0.), 4)]);
                edge(160);
                frame(server, [swipe(1, delta(40., 0.), 5)]);
                edge(180);
                frame(server, [swipe(1, end(false), 6)]);
                edge(180);
            })
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn pan_survives_clamp_and_grab() {
    isolated(
        "pan_survives_clamp_and_grab",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| pan(runtime, server)),
    );
}

fn pan(runtime: &Path, server: &Server) {
    let mut clients = [("Left", RED), ("Middle", GREEN), ("Right", BLUE)]
        .map(|(name, color)| window(runtime, server, 0, name, color));
    let (_, workspace) = server.call(|s| head(s, 0));
    server.refresh(move |s| s.workspace_pan(workspace, -240).unwrap());
    let initial = status(server, 0);
    let strip = || server.call(|s| [128, 440].map(|x| pixel(s, 0, x, 180)));
    // Column origins -240, 80, 400. Clamp at the left edge (0, 320, 640)
    // after establishing horizontal lock; the large vertical drift cannot
    // switch.
    assert_eq!(strip(), [GREEN, BLUE]);
    server.input(Motion(260., 220., 1));
    clients.iter_mut().for_each(reset);
    frame(
        server,
        [
            swipe(1, Phase::Begin, 2),
            swipe(1, delta(18., -3.), 3),
            swipe(1, delta(982., -2000.), 4),
        ],
    );
    assert_eq!(
        status(server, 0),
        WorkspaceStatus {
            mode: WorkspaceMode::Pan,
            offset: -1000,
            ..initial
        }
    );
    assert_eq!(strip(), [RED, GREEN]);
    frame(server, [swipe(1, end(true), 5)]);
    assert_eq!(status(server, 0), initial);
    assert_eq!(strip(), [GREEN, BLUE]);
    server.input(Motion(262., 220., 6));
    clients[1].expect(Event::Motion { x: 182., y: 220. });
    // A following successful pan must start at the original, not the clamped
    // position. Its last frame and the next ordinary hit must agree.
    frame(
        server,
        [swipe(1, Phase::Begin, 7), swipe(1, delta(80., 2.), 8)],
    );
    assert_eq!(strip(), [RED, GREEN]);
    frame(server, [swipe(1, end(false), 9)]);
    assert_eq!(status(server, 0), initial);
    assert_eq!(strip(), [RED, GREEN]);
    server.input(Motion(264., 220., 10));
    clients[1].expect(Event::Motion { x: 104., y: 220. });
    server.input(Button(BTN_LEFT, true, 11));
    clients[1].left_button(true, 11);
    send(
        server,
        [
            swipe(1, Phase::Begin, 12),
            swipe(1, delta(0., -160.), 13),
            swipe(1, end(false), 14),
        ],
    );
    server.input(Button(BTN_LEFT, false, 15));
    clients[1].left_button(false, 15);
    assert_eq!(status(server, 0), initial);
    assert_eq!(strip(), [RED, GREEN]);
    for client in &mut clients {
        client.sync();
        assert!(
            !client.pending.iter().any(|event| matches!(
                event,
                Event::PreferredScale(_)
                    | Event::LeftOutput(_)
                    | Event::EnteredOutput(_)
                    | Event::Button { .. }
            )),
            "{}: {:?}",
            client.name,
            client.pending
        );
    }
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn switch_once_on_release() {
    isolated(
        "switch_once_on_release",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| switch(runtime, server)),
    );
}

fn switch(runtime: &Path, server: &Server) {
    let mut other = window(runtime, server, 1, "Dock", BLUE);
    let mut pages = Pages::new(runtime, server, 0);
    let dock = status(server, 1);
    reset(&mut other);
    server.input(Motion(100., 80., 1));
    let visible = || {
        server.call(|s| {
            [
                pixel(s, 0, 220, 190),
                pixel(s, 0, 220, 430),
                pixel(s, 1, 240, 360),
            ]
        })
    };
    assert_eq!(visible(), [RED, RED, BLUE]);
    frame(
        server,
        [swipe(1, Phase::Begin, 2), swipe(1, delta(2., -120.), 3)],
    );
    let preview = WorkspaceStatus {
        mode: WorkspaceMode::Switch,
        offset: -120,
        ..pages.start
    };
    assert_eq!(status(server, 0), preview);
    assert_eq!(visible(), [RED, GREEN, BLUE]);
    send(
        server,
        [
            swipe(2, Phase::Begin, 4),
            swipe(2, delta(0., -180.), 5),
            swipe(2, end(true), 6),
        ],
    );
    assert_eq!(status(server, 0), preview);
    pages.passive();
    frame(server, [swipe(1, end(true), 7)]);
    send(server, [swipe(2, end(false), 8)]);
    assert_eq!(visible(), [RED, RED, BLUE]);
    assert_eq!(status(server, 0), pages.start);
    pages.passive();
    frame(
        server,
        [swipe(1, Phase::Begin, 9), swipe(1, delta(0., -96.), 10)],
    );
    assert_eq!(visible(), [RED, GREEN, BLUE]);
    pages.passive();
    frame(server, [swipe(1, end(false), 11)]);
    send(server, [swipe(1, end(false), 12)]);
    assert_eq!(visible(), [GREEN, GREEN, BLUE]);
    assert_eq!(status(server, 0), pages.switched());
    pages.red.expect(Event::KeyboardFocus(false));
    pages.green.expect(Event::KeyboardFocus(true));
    pages.green.output();
    assert_eq!(status(server, 1), dock);
    other.sync();
    assert!(
        other
            .pending
            .iter()
            .all(|e| matches!(e, Event::Released(_))),
        "unrelated output changed: {:?}",
        other.pending
    );
    // A normal client commit now gets a real callback on the new active head.
    pages.green.present(320, 480);
    server.call(|s| assert_eq!(s.deadline(), None));
}
