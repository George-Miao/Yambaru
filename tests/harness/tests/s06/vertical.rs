use std::path::Path;

use yambaru::TestInput::{Button, Motion};
use yambaru_core::layout::Mode;
use yambaru_harness::ClientEvent as Event;
use yambaru_wayland::native::{Gesture, Phase};
use yambaru_wayland::{WorkspaceMode, WorkspaceStatus};

use super::{
    BLUE, BTN_LEFT, Client, GREEN, Pages, RED, Server, delta, end, frame, gesture, head, pixel,
    reset, run, status, swipe,
};

fn vertical(server: &Server) {
    server.refresh(|s| s.workspace_layout(head(s, 0).1, Mode::Vertical).unwrap());
}

fn band(client: &mut Client, color: [u8; 3]) {
    assert!(client.client.ack_configure());
    let id = client.client.commit_acked(640, 240, color).unwrap();
    client.expect(Event::Frame(id));
}

fn pages(runtime: &Path, server: &Server) -> Pages {
    let mut pages = Pages::new(runtime, server, 0);
    vertical(server);
    pages.red.configure(640, 240);
    band(&mut pages.red, RED);
    server.input(Motion(200., 160., 1));
    reset(&mut pages.red);
    reset(&mut pages.green);
    pages
}

// Probe a pixel whose painted owner differs from the committed hit. Neither
// client may receive the click or feedback for a preview-only placement.
fn probe<'a>(
    server: &Server,
    x: f64,
    time: u32,
    clients: impl IntoIterator<Item = &'a mut Client>,
) {
    server.input(Motion(x, 160., time));
    server.input(Button(BTN_LEFT, true, time + 1));
    server.input(Button(BTN_LEFT, false, time + 2));
    for client in clients {
        client.sync();
        assert!(
            client
                .pending
                .iter()
                .all(|e| matches!(e, Event::Released(_) | Event::PointerFocus(None))),
            "{} received speculative events: {:?}",
            client.name,
            client.pending
        );
    }
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn vertical_pan_tracks_the_band_edge() {
    run("vertical::vertical_pan_tracks_the_band_edge", pan);
}

fn pan(runtime: &Path, server: &Server) {
    vertical(server);
    let mut clients = [("Top", RED), ("Middle", GREEN), ("Bottom", BLUE)].map(|(name, color)| {
        let mut client = Client::configured(runtime, name, 640, 240);
        band(&mut client, color);
        client
    });
    let initial = status(server, 0);
    let edge = |y: usize| {
        server.call(move |s| {
            for x in [40, 600] {
                assert_eq!(pixel(s, 0, x, y - 1), GREEN);
                assert_eq!(pixel(s, 0, x, y), BLUE);
            }
        });
    };
    edge(120);
    server.input(Motion(200., 160., 1));
    clients.iter_mut().for_each(reset);
    // X leads below threshold. Once Y locks, even a large leftward drift
    // must not switch to the empty tail.
    frame(
        server,
        [
            swipe(1, Phase::Begin, 2),
            swipe(1, delta(-9., 3.), 3),
            swipe(1, delta(0., 13.), 4),
            swipe(1, delta(-300., 152.), 5),
        ],
    );
    assert_eq!(
        status(server, 0),
        WorkspaceStatus {
            mode: WorkspaceMode::Pan,
            offset: -168,
            ..initial
        }
    );
    edge(288);
    server.call(|s| assert_eq!(pixel(s, 0, 600, 24), RED));
    probe(server, 320., 6, &mut clients);
    frame(server, [swipe(1, end(true), 9)]);
    assert_eq!(status(server, 0), initial);
    edge(120);
    server.input(Motion(322., 160., 10));
    clients[2].expect(Event::Motion { x: 322., y: 40. });

    frame(
        server,
        [swipe(1, Phase::Begin, 11), swipe(1, delta(0., 80.), 12)],
    );
    edge(200);
    frame(server, [swipe(1, end(false), 13)]);
    assert_eq!(status(server, 0), initial);
    edge(200);
    server.input(Motion(324., 160., 14));
    clients[1].expect(Event::Motion { x: 324., y: 200. });
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn horizontal_swipe_slides_workspaces_side_by_side() {
    run(
        "vertical::horizontal_swipe_slides_workspaces_side_by_side",
        switch,
    );
}

fn switch(runtime: &Path, server: &Server) {
    let mut pages = pages(runtime, server);
    // The next workspace still uses horizontal columns. Its left edge
    // enters from the right, against the full-width red band.
    let slide = |x: usize| {
        server.call(move |s| {
            assert_eq!(pixel(s, 0, x - 1, 100), RED);
            assert_eq!(pixel(s, 0, x, 100), GREEN);
            assert_eq!(pixel(s, 0, 620, 400), GREEN);
        });
    };
    server.call(|s| assert_eq!(pixel(s, 0, 620, 100), RED));
    frame(
        server,
        [
            swipe(1, Phase::Begin, 2),
            swipe(1, delta(-3., -9.), 3),
            swipe(1, delta(-13., 0.), 4),
            swipe(1, delta(-144., -300.), 5),
        ],
    );
    assert_eq!(
        status(server, 0),
        WorkspaceStatus {
            mode: WorkspaceMode::Switch,
            offset: -160,
            ..pages.start
        }
    );
    slide(480);
    probe(server, 580., 6, [&mut pages.red, &mut pages.green]);
    frame(server, [swipe(1, end(true), 9)]);
    assert_eq!(status(server, 0), pages.start);
    server.call(|s| assert_eq!(pixel(s, 0, 620, 100), RED));
    pages.passive();

    frame(
        server,
        [swipe(1, Phase::Begin, 10), swipe(1, delta(-96., 0.), 11)],
    );
    slide(544);
    pages.passive();
    frame(server, [swipe(1, end(false), 12)]);
    assert_eq!(status(server, 0), pages.switched());
    server.call(|s| assert_eq!(pixel(s, 0, 200, 100), GREEN));
    pages.red.expect(Event::KeyboardFocus(false));
    pages.green.expect(Event::KeyboardFocus(true));
    pages.green.output();
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn swipes_do_not_cross_a_layout_change_or_use_an_unpresented_axis() {
    run(
        "vertical::swipes_do_not_cross_a_layout_change_or_use_an_unpresented_axis",
        |runtime, server| {
            let pages = pages(runtime, server);
            let home = pages.first;
            frame(
                server,
                [swipe(1, Phase::Begin, 2), swipe(1, delta(-110., 0.), 3)],
            );
            assert_eq!(status(server, 0).mode, WorkspaceMode::Switch);
            server.refresh(move |s| {
                s.workspace_layout(home, Mode::Scroll).unwrap();
                s.workspace_input(swipe(1, end(false), 4));
                // A vertical swipe could switch under the new policy but
                // would only pan the display the user still sees.
                s.workspace_input(swipe(1, Phase::Begin, 5));
                s.workspace_input(swipe(1, delta(0., -110.), 6));
                s.workspace_input(swipe(1, end(false), 7));
            });
            assert_eq!(status(server, 0), pages.start);
            frame(
                server,
                [swipe(1, Phase::Begin, 8), swipe(1, delta(0., -110.), 9)],
            );
            assert_eq!(status(server, 0).mode, WorkspaceMode::Switch);
            frame(server, [swipe(1, end(false), 10)]);
            assert_eq!(status(server, 0), pages.switched());
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn overview_keeps_the_next_card_below() {
    run(
        "vertical::overview_keeps_the_next_card_below",
        |runtime, server| {
            let mut pages = pages(runtime, server);
            let pinch = |phase, time| gesture(1, Gesture::Pinch, phase, time);
            let update = Phase::Update {
                delta: (0., 0.),
                scale: 0.75,
                rotation: 0.,
            };
            frame(
                server,
                [
                    pinch(Phase::Begin, 2),
                    pinch(update, 3),
                    pinch(end(false), 4),
                ],
            );
            assert_eq!(status(server, 0).mode, WorkspaceMode::Overview);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 260, 204), RED);
                assert_eq!(pixel(s, 0, 260, 364), GREEN);
                // Each gutter arrow follows its own card, not the active
                // workspace. Compare the shafts with the actual frame color.
                let active = pixel(s, 0, 220, 240);
                let next = pixel(s, 0, 220, 400);
                assert_ne!(active, next);
                assert_eq!(pixel(s, 0, 200, 233), active);
                assert_ne!(pixel(s, 0, 193, 240), active);
                assert_eq!(pixel(s, 0, 193, 400), next);
                assert_ne!(pixel(s, 0, 200, 393), next);
            });
            pages.passive();
            server.input(Motion(260., 364., 5));
            server.refresh(|s| s.input(Button(BTN_LEFT, true, 6)));
            server.input(Button(BTN_LEFT, false, 7));
            assert_eq!(status(server, 0), pages.switched());
            // Sample the committed workspace away from the cursor hotspot.
            server.call(|s| assert_eq!(pixel(s, 0, 200, 364), GREEN));
            pages.red.expect(Event::KeyboardFocus(false));
            pages.green.expect(Event::KeyboardFocus(true));
            pages.green.output();
        },
    );
}
