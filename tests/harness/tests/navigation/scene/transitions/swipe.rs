use std::time::Duration;

use yambaru::TestInput::Key;
use yambaru_core::layout::Mode;
use yambaru_wayland::keyboard::Profile;

use super::{advance, enable, motion};
use crate::{GREEN, Motion, Pages, Phase, RED, Server, delta, end, frame, pixel, run, swipe};

fn seam(server: &Server) -> usize {
    server.call(|s| {
        let y = (1..480)
            .find(|&y| pixel(s, 0, 80, y) == GREEN)
            .expect("green page visible at the left of the strip");
        assert_eq!(pixel(s, 0, 80, y - 1), RED, "pages separated at row {y}");
        y
    })
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn reversing_swipe_tracks_the_last_presented_shortcut_edge() {
    run(
        "scene::transitions::swipe::reversing_swipe_tracks_the_last_presented_shortcut_edge",
        |runtime, server| {
            const SUPER: u32 = 125;
            const PAGE_DOWN: u32 = 109;

            motion(server);
            server.call(|s| s.install_keyboard(Profile::desktop().prepare().unwrap()));
            let _pages = Pages::new(runtime, server, 0);
            enable(server);
            server.input(Motion(216., 400., 1));
            server.refresh(|s| {
                s.input(Key(SUPER, true, 2));
                s.input(Key(PAGE_DOWN, true, 3));
                s.input(Key(PAGE_DOWN, false, 4));
                s.input(Key(SUPER, false, 5));
            });
            advance(server, 50);
            let shown = seam(server);

            // No frame between the clock change and the first finger motion.
            // The shortcut's 100 ms position was never on screen.
            server.refresh(|s| {
                s.workspace_time(Duration::from_millis(100)).unwrap();
                s.workspace_input(swipe(1, Phase::Begin, 6));
                s.workspace_input(swipe(1, delta(0., 40.), 7));
            });
            assert_eq!(seam(server), shown + 40);
            frame(server, [swipe(1, delta(0., 80.), 8)]);
            assert_eq!(seam(server), shown + 120);
            frame(server, [swipe(1, end(false), 9)]);
            assert_eq!(seam(server), shown + 120);
            advance(server, 380);
            server.call(|s| assert_eq!(pixel(s, 0, 80, 479), RED));
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn cancelled_swipe_keeps_the_previewed_layout() {
    run(
        "scene::transitions::swipe::cancelled_swipe_keeps_the_previewed_layout",
        |runtime, server| {
            motion(server);
            let pages = Pages::new(runtime, server, 0);
            enable(server);
            server.input(Motion(216., 178., 1));
            frame(
                server,
                [swipe(1, Phase::Begin, 2), swipe(1, delta(0., -160.), 3)],
            );
            let shown = seam(server);

            // A fresh vertical solve would center the tall green buffer in a
            // wide band, leaving x=80 empty. The departing column must stay put
            // within its page even as the page slides back out.
            server.refresh(move |s| {
                s.workspace_input(swipe(1, end(true), 4));
                s.workspace_layout(pages.second, Mode::Vertical).unwrap();
            });
            assert_eq!(seam(server), shown);
            advance(server, 60);
            assert!(seam(server) > shown);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn forward_swipe_does_not_skip_the_partially_arrived_workspace() {
    run(
        "scene::transitions::swipe::forward_swipe_does_not_skip_the_partially_arrived_workspace",
        |runtime, server| {
            motion(server);
            let pages = Pages::new(runtime, server, 0);
            enable(server);
            server.input(Motion(216., 400., 1));
            server.refresh(move |s| s.workspace_activate(pages.second).unwrap());
            advance(server, 40);
            let before = seam(server);
            frame(
                server,
                [swipe(1, Phase::Begin, 2), swipe(1, delta(0., -120.), 3)],
            );
            assert_eq!(seam(server), before - 120);
            frame(server, [swipe(1, end(false), 4)]);
            assert_eq!(seam(server), before - 120);
            advance(server, 320);
            server.call(|s| assert_eq!(pixel(s, 0, 80, 0), GREEN));
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn incoming_page_settles_from_the_presented_layout() {
    run(
        "scene::transitions::swipe::incoming_page_settles_from_the_presented_layout",
        |runtime, server| {
            motion(server);
            let pages = Pages::new(runtime, server, 0);
            enable(server);
            server.input(Motion(216., 178., 1));
            frame(
                server,
                [swipe(1, Phase::Begin, 2), swipe(1, delta(0., -160.), 3)],
            );
            let shown = seam(server);
            server.refresh(move |s| {
                s.workspace_input(swipe(1, end(false), 4));
                s.workspace_layout(pages.second, Mode::Vertical).unwrap();
            });
            assert_eq!(seam(server), shown);
            advance(server, 280);
            server.call(|s| assert_eq!(pixel(s, 0, 320, 100), GREEN));
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn release_reverses_an_unpresented_swipe_update_from_the_visible_pair() {
    run("scene::transitions::swipe::release_reverses_an_unpresented_swipe_update_from_the_visible_pair",|runtime,server|{
        motion(server);
        let pages=Pages::new(runtime,server,0);
        server.refresh(move|s|s.workspace_activate(pages.second).unwrap());
        enable(server);
        server.input(Motion(216.,178.,1));
        frame(server,[swipe(1,Phase::Begin,2),swipe(1,delta(0.,150.),3)]);
        let shown=seam(server);
        // The empty third workspace was requested but has not been drawn.
        frame(server,[swipe(1,delta(0.,-270.),4),swipe(1,end(false),5)]);
        assert_eq!(seam(server),shown);
        advance(server,280);
        server.call(|s|{
            let landed=pixel(s,0,80,240);
            assert_ne!(landed,GREEN);
            assert_ne!(landed,RED);
        });
    });
}
