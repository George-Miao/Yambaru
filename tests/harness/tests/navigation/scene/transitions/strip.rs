use yambaru::TestInput::Key;
use yambaru_core::layout::Mode;
use yambaru_harness::ClientEvent as Event;
use yambaru_wayland::{SceneProfile, Timing};

use super::{advance, enable, motion, style};
use crate::{BLUE, Client, GREEN, Pages, RED, Server, head, pixel, run, window};

const YELLOW: [u8; 3] = [255, 255, 0];
const SUPER: u32 = 125;
const LEFT: u32 = 105;
const RIGHT: u32 = 106;

fn focus(server: &Server, arrow: u32, time: u32) {
    server.refresh(move |s| {
        s.input(Key(SUPER, true, time));
        s.input(Key(arrow, true, time + 1));
        s.input(Key(arrow, false, time + 2));
        s.input(Key(SUPER, false, time + 3));
    });
}

// Measure the green/blue seam rather than assuming an easing curve. The outer
// neighbors must meet those columns exactly one tile away, even mid-scroll.
fn strip(server: &Server) -> usize {
    server.call(|s| {
        let seam = (0..640)
            .find(|&x| pixel(s, 0, x, 120) == BLUE)
            .expect("blue column visible");
        for x in 0..640 {
            let expected = if x + 320 < seam {
                RED
            } else if x < seam {
                GREEN
            } else if x < seam + 320 {
                BLUE
            } else {
                YELLOW
            };
            assert_eq!(pixel(s, 0, x, 120), expected, "x={x}, seam={seam}");
        }
        seam
    })
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn clipped_bands_follow_vertical_pan() {
    run(
        "scene::transitions::strip::clipped_bands_follow_vertical_pan",
        |runtime, server| {
            motion(server);
            let workspace = server.call(|s| head(s, 0).1);
            server.refresh(move |s| s.workspace_layout(workspace, Mode::Vertical).unwrap());
            let _bands = [
                ("First", RED),
                ("Second", GREEN),
                ("Third", BLUE),
                ("Last", YELLOW),
            ]
            .map(|(name, color)| {
                let mut client = Client::configured(runtime, name, 640, 240);
                assert!(client.client.ack_configure());
                let id = client.client.commit_acked(640, 240, color).unwrap();
                client.expect(Event::Frame(id));
                client
            });
            let pan = || server.refresh(move |s| s.workspace_pan(workspace, -240).unwrap());
            pan();
            enable(server);
            pan();
            for (ms, range) in [(25, 121..240), (120, 241..360)] {
                advance(server, ms);
                server.call(move |s| {
                    let seam = (0..480).find(|&y| pixel(s, 0, 120, y) == BLUE).unwrap();
                    assert!(range.contains(&seam), "seam={seam}");
                    for y in 0..480 {
                        let expected = if y + 240 < seam {
                            RED
                        } else if y < seam {
                            GREEN
                        } else if y < seam + 240 {
                            BLUE
                        } else {
                            YELLOW
                        };
                        assert_eq!(pixel(s, 0, 120, y), expected, "y={y}, seam={seam}");
                    }
                });
            }
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn reversing_a_page_preserves_the_departing_column() {
    run(
        "scene::transitions::strip::reversing_a_page_preserves_the_departing_column",
        |runtime, server| {
            motion(server);
            let pages = Pages::new(runtime, server, 0);
            let _columns = [("Second", GREEN), ("Third", BLUE), ("Last", YELLOW)]
                .map(|(name, color)| window(runtime, server, 0, name, color));
            focus(server, LEFT, 1);
            server.refresh(|s| {
                s.set_workspace_scene(SceneProfile {
                    timing: Timing::new(0, 200, 0, 0, 0).unwrap(),
                    style: style(),
                })
                .unwrap()
            });
            focus(server, LEFT, 5);
            advance(server, 25);
            let seam = strip(server);
            assert!((161..320).contains(&seam));
            server.refresh(move |s| s.workspace_activate(pages.second).unwrap());
            advance(server, 40);
            assert_eq!(strip(server), seam);
            server.refresh(move |s| s.workspace_activate(pages.first).unwrap());
            assert_eq!(strip(server), seam);
            advance(server, 60);
            assert!((seam..320).contains(&strip(server)));
            advance(server, 240);
            assert_eq!(strip(server), 480);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn clipped_neighbors_scroll_with_the_focused_columns() {
    run(
        "scene::transitions::strip::clipped_neighbors_scroll_with_the_focused_columns",
        |runtime, server| {
            motion(server);
            let _columns = [
                ("First", RED),
                ("Second", GREEN),
                ("Third", BLUE),
                ("Last", YELLOW),
            ]
            .map(|(name, color)| window(runtime, server, 0, name, color));
            focus(server, LEFT, 1);
            assert_eq!(strip(server), 160);
            enable(server);

            // With blue centered, red is completely clipped. Yellow must stay
            // on screen until blue reaches the right edge. Reverse from green.
            focus(server, LEFT, 5);
            advance(server, 25);
            assert!((161..320).contains(&strip(server)));
            advance(server, 120);
            assert!((321..480).contains(&strip(server)));
            advance(server, 200);
            assert_eq!(strip(server), 480);

            focus(server, RIGHT, 9);
            advance(server, 225);
            assert!((321..480).contains(&strip(server)));
            advance(server, 320);
            assert!((161..320).contains(&strip(server)));
            advance(server, 400);
            assert_eq!(strip(server), 160);

            // Reverse before yellow has left the output. Its first frame
            // on the return path must use the same still-visible crop.
            focus(server, LEFT, 13);
            advance(server, 470);
            let turn = strip(server);
            assert!((161..320).contains(&turn));
            focus(server, RIGHT, 17);
            assert_eq!(strip(server), turn);
            advance(server, 540);
            assert!((161..turn).contains(&strip(server)));
            advance(server, 670);
            assert_eq!(strip(server), 160);
        },
    );
}
