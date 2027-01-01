mod focus;
mod strip;
mod swipe;

use std::path::Path;

use yambaru_wayland::{SceneProfile, Style, Timing};

use super::{accept, advance, scene};
use crate::{
    BLUE, Event, GREEN, Motion, Pages, Phase, RED, Server, delta, end, frame, head, pixel, reset,
    run, status, swipe, window,
};

fn style() -> Style {
    Style {
        radius: 0,
        ring: 0,
        shadow: 0,
        inactive_dim: 0,
        preview_dim: 0,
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

fn idle_until(server: &Server, ms: u64) {
    let before = server.call(move |s| {
        assert_eq!(s.workspace_scene_active(0), Some(false));
        assert_eq!(s.workspace_scene_active(1), Some(false));
        let before = s.workspace_frame().unwrap();
        s.workspace_time(std::time::Duration::from_millis(ms))
            .unwrap();
        before
    });
    server.call(move |s| assert_eq!(s.workspace_frame(), Some(before)));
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
        assert_eq!(pixel(s, 0, 639, 479), BLUE);
        assert_eq!(s.workspace_scene_active(0), Some(false));
    });
    idle_until(server, 60);
    reset(&mut app);
    app.client.fullscreen(None).unwrap();
    accept(&mut app, 320, 480, GREEN);
    server.call(|s| {
        assert_eq!(pixel(s, 0, 639, 479), GREEN);
        assert_eq!(pixel(s, 0, 160, 12), GREEN);
    });
    advance(server, 135);
    server.call(|s| {
        assert_ne!(pixel(s, 0, 639, 240), GREEN);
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
            idle_until(server, 50);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 370, 240), BLUE);
                assert_eq!(pixel(s, 0, 610, 240), BLUE);
            });
            idle_until(server, 200);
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
fn late_fullscreen_reply_lands_with_its_committed_aspect() {
    run(
        "scene::transitions::late_fullscreen_reply_lands_with_its_committed_aspect",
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
            // A late square response gets its real centered 480x480 fit on
            // the first receipt, not a distorted frame at the old aspect.
            assert!(app.client.ack_configure());
            let id = app.client.commit_acked(480, 480, BLUE).unwrap();
            app.expect(Event::Frame(id));
            server.call(|s| {
                assert_ne!(pixel(s, 0, 79, 24), BLUE);
                assert_eq!(pixel(s, 0, 80, 24), BLUE);
                assert_eq!(pixel(s, 0, 559, 455), BLUE);
                assert_ne!(pixel(s, 0, 560, 455), BLUE);
            });
            idle_until(server, 400);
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
fn closing_mid_restore_preserves_the_displayed_fit() {
    run(
        "scene::transitions::closing_mid_restore_preserves_the_displayed_fit",
        |runtime, server| {
            motion(server);
            let mut app = window(runtime, server, 0, "Fading", RED);
            enable(server);
            app.client.shell().1.set_fullscreen(None);
            accept(&mut app, 640, 480, GREEN);
            reset(&mut app);
            app.client.fullscreen(None).unwrap();
            accept(&mut app, 320, 480, BLUE);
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
fn fractional_letterbox_clears_on_the_first_fullscreen_frame() {
    run(
        "scene::transitions::fractional_letterbox_clears_on_the_first_fullscreen_frame",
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
            server.call(|s| {
                let (output, _) = crate::head(s, 1);
                let fit = s
                    .workspace_surface(super::owner(s, 1).window)
                    .unwrap()
                    .displayed(output)
                    .unwrap()
                    .fit();
                assert!(fit.contains(800., 0.25));
                assert_eq!(pixel(s, 1, 230, 0), BLUE);
                assert_eq!(pixel(s, 1, 959, 719), BLUE);
            });
            idle_until(server, 200);
            server.call(|s| assert_eq!(pixel(s, 1, 230, 0), BLUE));
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn workspaces_share_a_moving_edge() {
    run("scene::transitions::workspaces_share_a_moving_edge", slide);
}

fn slide(runtime: &Path, server: &Server) {
    motion(server);
    let pages = Pages::new(runtime, server, 1);
    enable(server);
    server.refresh(move |s| s.workspace_activate(pages.second).unwrap());
    server.call(|s| {
        assert_eq!(
            pixel(s, 1, 165, 360),
            RED,
            "outgoing page vanished at switch"
        );
        assert_eq!(s.workspace_scene_active(1), Some(true));
        assert_eq!(s.workspace_scene_active(0), Some(false));
    });
    advance(server, 50);
    server.call(|s| {
        assert_eq!(pixel(s, 1, 165, 20), RED);
        assert_eq!(pixel(s, 1, 165, 695), GREEN);
    });
    advance(server, 220);
    server.call(|s| assert_eq!(pixel(s, 1, 165, 20), GREEN));
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn switch_release_and_cancel_keep_both_sides_of_the_swipe() {
    run(
        "scene::transitions::switch_release_and_cancel_keep_both_sides_of_the_swipe",
        |runtime, server| {
            motion(server);
            let pages = Pages::new(runtime, server, 0);
            enable(server);
            server.input(Motion(216., 178., 1));
            let seam = || {
                server.call(|s| {
                    let seam = (0..480)
                        .find(|&y| pixel(s, 0, 128, y) == GREEN)
                        .unwrap_or(480);
                    for y in 0..480 {
                        assert_eq!(
                            pixel(s, 0, 128, y),
                            if y < seam { RED } else { GREEN },
                            "row {y}"
                        );
                    }
                    seam
                })
            };
            let drag = |t| {
                frame(
                    server,
                    [swipe(1, Phase::Begin, t), swipe(1, delta(0., -140.), t + 1)],
                )
            };
            drag(2);
            assert_eq!(seam(), 340);
            frame(server, [swipe(1, end(true), 4)]);
            assert_eq!(seam(), 340);
            advance(server, 65);
            assert!((341..480).contains(&seam()));
            advance(server, 280);
            assert_eq!(seam(), 480);
            assert_eq!(status(server, 0), pages.start);
            drag(5);
            assert_eq!(seam(), 340);
            frame(server, [swipe(1, end(false), 7)]);
            assert_eq!(seam(), 340);
            advance(server, 370);
            assert!((1..340).contains(&seam()));
            advance(server, 560);
            assert_eq!(seam(), 0);
            assert_eq!(status(server, 0), pages.switched());
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn rapid_page_changes_keep_the_visible_stack_and_stop_on_reduced_motion() {
    run(
        "scene::transitions::rapid_page_changes_keep_the_visible_stack_and_stop_on_reduced_motion",
        |runtime, server| {
            motion(server);
            let pages = Pages::new(runtime, server, 0);
            let second = pages.second;
            let tail = server.call(|s| {
                *s.workspace_scene()
                    .unwrap()
                    .desktop()
                    .list(head(s, 0).0)
                    .unwrap()
                    .last()
                    .unwrap()
            });
            assert_ne!(tail, second);
            enable(server);
            server.refresh(move |s| s.workspace_activate(second).unwrap());
            advance(server, 48);
            let strip =
                || server.call(|s| (0..480).map(|y| pixel(s, 0, 120, y)).collect::<Vec<_>>());
            let before = strip();
            assert_eq!(before[0], RED);
            assert_eq!(before[479], GREEN);
            server.refresh(move |s| s.workspace_activate(tail).unwrap());
            assert_eq!(strip(), before);
            advance(server, 105);
            let mid = strip();
            assert!(mid.contains(&GREEN));
            assert_ne!(mid[479], GREEN);
            server.refresh(|s| {
                s.set_workspace_scene(SceneProfile {
                    style: style(),
                    timing: Timing::REDUCED,
                })
                .unwrap()
            });
            let empty = strip();
            assert!(!empty.contains(&RED) && !empty.contains(&GREEN));
            server.call(|s| assert_eq!(s.workspace_scene_active(0), Some(false)));
            server.refresh(move |s| s.workspace_activate(second).unwrap());
            assert!(strip().iter().all(|&p| p == GREEN));
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn vertical_layout_switches_across_the_width_and_zero_move_skips_the_open() {
    use yambaru_core::layout::Mode;

    run("scene::transitions::vertical_layout_switches_across_the_width_and_zero_move_skips_the_open", |runtime, server| {
        motion(server);
        let mut pages=Pages::new(runtime,server,0);
        let (first,second)=(pages.first,pages.second);
        server.refresh(move|s|s.workspace_layout(first,Mode::Vertical).unwrap());
        accept(&mut pages.red,640,240,RED);
        enable(server);
        server.refresh(move|s|s.workspace_activate(second).unwrap());
        server.call(|s|assert_eq!(pixel(s,0,639,120),RED));
        advance(server,40);
        server.call(|s| {
            let seam = (0..640).find(|&x|pixel(s,0,x,120)==GREEN).unwrap();
            assert!((1..640).contains(&seam));
            assert_eq!(pixel(s,0,seam-1,120),RED);
            assert_eq!(pixel(s,0,seam,400),GREEN);
        });
        advance(server,200);
        server.refresh(move|s| {
            s.set_workspace_scene(SceneProfile {style:style(),timing:Timing::new(200,0,200,150,240).unwrap()}).unwrap();
            s.workspace_activate(first).unwrap();
        });
        server.call(|s| {
            assert_eq!(pixel(s,0,639,120),RED);
            assert_eq!(s.workspace_scene_active(0),Some(false));
        });
    });
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn fullscreen_and_page_motion_share_the_same_visible_edges() {
    run(
        "scene::transitions::fullscreen_and_page_motion_share_the_same_visible_edges",
        |runtime, server| {
            motion(server);
            let mut pages = Pages::new(runtime, server, 0);
            let (first, second) = (pages.first, pages.second);
            enable(server);
            server.refresh(move |s| s.workspace_activate(second).unwrap());
            advance(server, 60);
            let row = || server.call(|s| (0..640).map(|x| pixel(s, 0, x, 460)).collect::<Vec<_>>());
            let initial = row();
            assert_eq!(initial[319], GREEN);
            assert_ne!(initial[320], GREEN);
            reset(&mut pages.green);
            pages.green.client.shell().1.set_fullscreen(None);
            accept(&mut pages.green, 640, 480, BLUE);
            let edge = || row().into_iter().take_while(|&p| p == BLUE).count();
            assert_eq!(edge(), 640);
            reset(&mut pages.green);
            pages.green.client.fullscreen(None).unwrap();
            accept(&mut pages.green, 320, 480, BLUE);
            assert_eq!(edge(), 640);
            advance(server, 95);
            let halfway = edge();
            assert!((321..640).contains(&halfway));
            server.refresh(move |s| s.workspace_activate(first).unwrap());
            assert_eq!(
                edge(),
                halfway,
                "switch refit the stretched outgoing client"
            );
            server.refresh(move |s| s.workspace_activate(second).unwrap());
            assert_eq!(edge(), halfway, "reversal discarded the displayed stretch");
            advance(server, 295);
            assert_eq!(edge(), 320);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn hiding_a_departing_member_stops_sampling_it() {
    run(
        "scene::transitions::hiding_a_departing_member_stops_sampling_it",
        |runtime, server| {
            motion(server);
            let pages = Pages::new(runtime, server, 0);
            let placement = server.call(|s| super::owner(s, 0));
            enable(server);
            server.refresh(move |s| s.workspace_activate(pages.second).unwrap());
            advance(server, 40);
            server.call(|s| assert_eq!(pixel(s, 0, 128, 20), RED));
            server.refresh(move |s| s.workspace_hide(placement).unwrap());
            server.call(|s| {
                assert_ne!(pixel(s, 0, 128, 20), RED);
                assert_eq!(pixel(s, 0, 128, 460), GREEN);
            });
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn dismissing_a_menu_after_landing_erases_its_overhang() {
    run(
        "scene::transitions::dismissing_a_menu_after_landing_erases_its_overhang",
        |runtime, server| {
            motion(server);
            let mut pages = Pages::new(runtime, server, 0);
            server.call(|s| {
                s.workspace_float(super::owner(s, 0), Some(super::rect(50, 100, 88, 120)))
                    .unwrap()
            });
            accept(&mut pages.red, 88, 120, RED);
            let sample = || server.call(|s| pixel(s, 0, 140, 180));
            let clear = sample();
            enable(server);
            server.refresh(move |s| s.workspace_activate(pages.second).unwrap());
            advance(server, 200);
            server.refresh(move |s| s.workspace_activate(pages.first).unwrap());
            advance(server, 320);
            let (_, _, menu) = pages.red.client.show_children().unwrap();
            pages.red.expect(Event::Frame(menu));
            advance(server, 400);
            assert_ne!(sample(), clear);
            pages.red.client.dismiss_popup().unwrap();
            pages.red.sync();
            server.frames(
                |s| s.input(Motion(200., 350., 5)),
                move |s| pixel(s, 0, 140, 180) == clear,
            );
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn fullscreen_retains_the_moving_neighbor_until_covered() {
    run(
        "scene::transitions::fullscreen_retains_the_moving_neighbor_until_covered",
        |runtime, server| {
            motion(server);
            let mut pages = Pages::new(runtime, server, 0);
            server.refresh(move |s| s.workspace_activate(pages.second).unwrap());
            let _peer = window(runtime, server, 0, "Right", BLUE);
            server.call(|s| assert_eq!(pixel(s, 0, 610, 460), BLUE));
            server.refresh(move |s| s.workspace_activate(pages.first).unwrap());
            enable(server);
            server.refresh(move |s| s.workspace_activate(pages.second).unwrap());
            advance(server, 60);
            reset(&mut pages.green);
            pages.green.client.shell().1.set_fullscreen(None);
            // Keep the old image in flight while the page continues to
            // move. Wait for the real configure barrier to release it.
            pages.green.configure(640, 480);
            server.refresh(|s| s.input(Motion(612., 400., 1)));
            server.call(|s| {
                assert_eq!(pixel(s, 0, 610, 460), BLUE);
                assert_ne!(pixel(s, 0, 610, 140), BLUE);
            });
            advance(server, 95);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 610, 140), BLUE);
                assert_eq!(pixel(s, 0, 610, 460), BLUE);
            });
            assert!(pages.green.client.ack_configure());
            let full = pages.green.client.commit_acked(640, 480, GREEN).unwrap();
            pages.green.expect(Event::Frame(full));
            server.call(|s| assert_eq!(pixel(s, 0, 610, 460), GREEN));
            advance(server, 260);
            server.call(|s| assert_eq!(pixel(s, 0, 610, 460), GREEN));
            reset(&mut pages.green);
            pages.green.client.fullscreen(None).unwrap();
            accept(&mut pages.green, 320, 480, GREEN);
            advance(server, 320);
            server.call(|s| assert_eq!(pixel(s, 0, 610, 460), BLUE));
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn desktop_spring_reverses_from_the_confirmed_seam() {
    run(
        "scene::transitions::desktop_spring_reverses_from_the_confirmed_seam",
        |runtime, server| {
            motion(server);
            let pages = Pages::new(runtime, server, 0);
            let (first, second) = (pages.first, pages.second);
            server.refresh(|s| {
                s.set_workspace_scene(SceneProfile {
                    timing: Timing::default(),
                    style: style(),
                })
                .unwrap()
            });
            let check = |seam: usize| {
                server.call(move |s| {
                    assert_eq!(pixel(s, 0, 120, seam - 1), RED);
                    assert_eq!(pixel(s, 0, 120, seam), GREEN);
                })
            };
            server.refresh(move |s| s.workspace_activate(second).unwrap());
            advance(server, 16);
            check(436);
            advance(server, 50);
            check(255);
            // The old motion's 100 ms sample has not been presented.
            server.refresh(move |s| {
                s.workspace_time(std::time::Duration::from_millis(100))
                    .unwrap();
                s.workspace_activate(first).unwrap();
            });
            check(255);
            advance(server, 150);
            check(361);
            advance(server, 392);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 120, 479), RED);
                assert_eq!(s.workspace_scene_active(0), Some(false));
            });
        },
    );
}
