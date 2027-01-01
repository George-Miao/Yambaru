use std::path::Path;

use yambaru_wayland::{SceneProfile, Style, Timing};

use super::{accept, advance, scene};
use crate::{BLUE, Event, GREEN, RED, Server, pixel, reset, run, window};

fn style() -> Style {
    Style {
        radius: 0,
        ring: 0,
        shadow: 0,
        inactive_dim: 0,
        ..Style::default()
    }
}

fn motion(server: &Server) {
    scene(
        server,
        SceneProfile {
            timing: Timing::REDUCED,
            style: style(),
        },
    );
}

fn enable(server: &Server) {
    server.refresh(|s| {
        s.set_workspace_scene(SceneProfile {
            timing: Timing::new(160, 200, 200, 140, 280).unwrap(),
            style: style(),
        })
        .unwrap()
    });
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn fullscreen_keeps_its_height_when_a_wider_buffer_arrives() {
    run(
        "scene::transitions::fullscreen_keeps_its_height_when_a_wider_buffer_arrives",
        grow,
    );
}

fn grow(runtime: &Path, server: &Server) {
    motion(server);
    let mut app = window(runtime, server, 0, "Expanding", RED);
    enable(server);
    app.client.shell().1.set_fullscreen(None);
    accept(&mut app, 640, 480, BLUE);
    server.call(|s| {
        assert_eq!(
            pixel(s, 0, 160, 12),
            BLUE,
            "new buffer shrank inside the old slot"
        );
        assert_ne!(pixel(s, 0, 520, 240), BLUE, "jumped to fullscreen");
    });
    advance(server, 60);
    server.call(|s| {
        assert_eq!(pixel(s, 0, 160, 468), BLUE);
        assert_eq!(pixel(s, 0, 352, 240), BLUE);
    });
    let edge = server.call(|s| (320..640).find(|&x| pixel(s, 0, x, 240) != BLUE).unwrap());
    assert!((450..635).contains(&edge));
    reset(&mut app);
    app.client.fullscreen(None).unwrap();
    accept(&mut app, 320, 480, GREEN);
    server.call(move |s| {
        assert_eq!(pixel(s, 0, edge - 1, 240), GREEN);
        assert_ne!(pixel(s, 0, edge, 240), GREEN);
        assert_eq!(pixel(s, 0, 160, 12), GREEN);
    });
    advance(server, 135);
    server.call(move |s| {
        assert_ne!(pixel(s, 0, edge - 1, 240), GREEN);
        assert_eq!(pixel(s, 0, 325, 240), GREEN);
    });
    advance(server, 260);
    server.call(|s| {
        assert_eq!(pixel(s, 0, 310, 240), GREEN);
        assert_ne!(pixel(s, 0, 330, 240), GREEN);
        assert_eq!(s.workspace_scene_active(0), Some(false));
    });
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn fullscreen_reveals_the_neighbor_without_a_second_open() {
    run(
        "scene::transitions::fullscreen_reveals_the_neighbor_without_a_second_open",
        |runtime, server| {
            motion(server);
            let mut app = window(runtime, server, 0, "First", RED);
            let _peer = window(runtime, server, 0, "Behind", GREEN);
            server.call(|s| assert_eq!(pixel(s, 0, 610, 240), GREEN));
            enable(server);
            app.client.shell().1.set_fullscreen(None);
            accept(&mut app, 640, 480, BLUE);
            advance(server, 50);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 370, 240), BLUE);
                assert_eq!(pixel(s, 0, 610, 240), GREEN);
            });
            advance(server, 200);
            server.call(|s| assert_eq!(pixel(s, 0, 610, 240), BLUE));
            reset(&mut app);
            app.client.fullscreen(None).unwrap();
            accept(&mut app, 320, 480, RED);
            server.call(|s| assert_eq!(pixel(s, 0, 610, 240), RED));
            advance(server, 250);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 345, 240), RED);
                assert_eq!(pixel(s, 0, 610, 240), GREEN);
            });
            advance(server, 400);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 319, 240), RED);
                assert_eq!(pixel(s, 0, 320, 240), GREEN);
            });
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn late_fullscreen_reply_keeps_the_displayed_body_through_landing() {
    run(
        "scene::transitions::late_fullscreen_reply_keeps_the_displayed_body_through_landing",
        |runtime, server| {
            motion(server);
            let mut app = window(runtime, server, 0, "Letterbox", RED);
            let square = app.client.commit_acked(320, 320, RED).unwrap();
            app.expect(Event::Frame(square));
            reset(&mut app);
            enable(server);
            app.client.shell().1.set_fullscreen(None);
            app.configure(640, 480);
            // Let the real configure barrier expire without a new buffer.
            server.frames(
                |s| s.input(yambaru::TestInput::Motion(612., 400., 1)),
                |s| s.workspace_scene_active(0) == Some(true),
            );
            server.call(|s| {
                assert_ne!(pixel(s, 0, 160, 79), RED);
                assert_eq!(pixel(s, 0, 160, 80), RED);
                assert_eq!(pixel(s, 0, 160, 399), RED);
                assert_ne!(pixel(s, 0, 160, 400), RED);
            });
            advance(server, 200);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 630, 24), RED);
                assert_eq!(s.workspace_scene_active(0), Some(false));
            });
            // A late client that kept its square aspect should ease to the
            // centered 480x480 body, never pop back into a smaller rectangle.
            assert!(app.client.ack_configure());
            let id = app.client.commit_acked(480, 480, BLUE).unwrap();
            app.expect(Event::Frame(id));
            server.call(|s| assert_eq!(pixel(s, 0, 630, 24), BLUE));
            advance(server, 255);
            server.call(|s| {
                assert_ne!(pixel(s, 0, 635, 240), BLUE);
                assert_eq!(pixel(s, 0, 580, 240), BLUE);
            });
            advance(server, 400);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 80, 240), BLUE);
                assert_eq!(pixel(s, 0, 559, 240), BLUE);
                assert_ne!(pixel(s, 0, 560, 240), BLUE);
                assert_eq!(s.workspace_scene_active(0), Some(false));
            });
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn closing_mid_expansion_preserves_the_displayed_fit() {
    run(
        "scene::transitions::closing_mid_expansion_preserves_the_displayed_fit",
        |runtime, server| {
            motion(server);
            let mut app = window(runtime, server, 0, "Fading", RED);
            enable(server);
            app.client.shell().1.set_fullscreen(None);
            accept(&mut app, 640, 480, BLUE);
            advance(server, 40);
            server.call(|s| assert_eq!(pixel(s, 0, 160, 8), BLUE));
            app.client.close().unwrap();
            server.call(|s| assert_eq!(pixel(s, 0, 160, 8), BLUE));
            advance(server, 110);
            server.call(|s| {
                let background = pixel(s, 0, 622, 8);
                super::half(pixel(s, 0, 160, 8), BLUE, background);
            });
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn fractional_letterbox_keeps_the_same_edge_on_fullscreen_entry() {
    run(
        "scene::transitions::fractional_letterbox_keeps_the_same_edge_on_fullscreen_entry",
        |runtime, server| {
            motion(server);
            let mut app = window(runtime, server, 1, "Odd height", RED);
            let short = app.client.commit_acked(320, 479, RED).unwrap();
            app.expect(Event::Frame(short));
            reset(&mut app);
            enable(server);
            let top = || {
                server.call(|s| {
                    let (output, _) = crate::head(s, 1);
                    let owner = super::owner(s, 1);
                    let fit = s
                        .workspace_surface(owner.window)
                        .unwrap()
                        .displayed(output)
                        .unwrap()
                        .fit();
                    assert!(fit.contains(800., 0.75));
                    assert!(!fit.contains(800., 0.25));
                    [0, 1, 2].map(|y| pixel(s, 1, 230, y))
                })
            };
            let edge = top();
            assert_ne!(edge[0], RED);
            assert_eq!(edge[1], RED);
            app.client.shell().1.set_fullscreen(None);
            accept(&mut app, 640, 480, BLUE);
            let entered = top();
            assert_eq!(entered[0], edge[0]);
            assert_eq!(entered[1], BLUE);
            advance(server, 200);
            server.call(|s| assert_eq!(pixel(s, 1, 230, 0), BLUE));
        },
    );
}
