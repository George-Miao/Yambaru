use std::path::Path;

use yambaru_core::{Placement, Subscription};
use yambaru_wayland::{SceneProfile, Style, Timing};

use super::{accept, owner, rect, scene};
use crate::{BLUE, Event, GREEN, RED, Server, attach, head, pixel, run, window};

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn rings_follow_seat_and_preview_at_both_scales() {
    run(
        "scene::appearance::rings_follow_seat_and_preview_at_both_scales",
        rings,
    );
}

fn rings(runtime: &Path, server: &Server) {
    let profile = |opacity| SceneProfile {
        timing: Timing::REDUCED,
        style: Style {
            radius: 40,
            ring: 4,
            shadow: 0,
            inactive_dim: 255,
            preview_dim: 0,
            opacity,
            ..Style::default()
        },
    };
    scene(server, profile(128));
    let mut app = window(runtime, server, 0, "Shared", RED);
    app.expect(Event::KeyboardFocus(true));
    let window_id = server.call(|s| {
        let id = owner(s, 0).window;
        let (_, preview) = head(s, 1);
        s.workspace_subscribe(preview, "share", Subscription::Saved)
            .unwrap();
        s.workspace_share(id, "share").unwrap();
        id
    });
    let preview = app.output();
    app.expect(Event::OutputScale(preview, 2));
    attach(&mut app, 320, RED);
    server.call(|s| {
        // Insets of 10 and 20 logical pixels straddle the radius-40 arc.
        // A radius of 40 *physical* pixels wrongly covers the outer B sample.
        for (id, right, bottom, inset) in [(0, 320, 480, 10), (1, 480, 720, 15)] {
            let backdrop = pixel(s, id, right + 50, bottom - inset);
            assert_eq!(pixel(s, id, right - inset, bottom - inset), backdrop);
            let interior = pixel(s, id, right - 2 * inset, bottom - 2 * inset);
            super::half(interior, RED, backdrop);
            assert_eq!(pixel(s, id, right / 2, bottom / 2), interior);
        }
    });
    server.refresh(move |s| s.set_workspace_scene(profile(255)).unwrap());
    let check = |ring, body| {
        server.call(move |s| {
            // Four logical pixels inside each right edge, not four device
            // pixels.
            for (output, right, width, edge, content) in [
                (0, 320, 4, ring, body),
                (1, 480, 6, [0xbf, 0x9b, 0xff], RED),
            ] {
                assert_eq!(pixel(s, output, right - 1, 200), edge);
                assert_eq!(pixel(s, output, right - width, 200), edge);
                assert_eq!(pixel(s, output, right - width - 1, 200), content);
            }
        });
    };
    check([0x80, 0xb5, 0xff], RED);
    let mut peer = window(runtime, server, 0, "Focused", GREEN);
    peer.expect(Event::KeyboardFocus(true));
    app.expect(Event::KeyboardFocus(false));
    attach(&mut peer, 320, GREEN);
    check([0x61, 0x71, 0x86], [0; 3]);

    // A real activation request lacking a press serial asks for attention,
    // not a seat transfer. Only the owner's ring should become urgent.
    let (grant, events) = peer.client.activation_token(None).unwrap();
    peer.pending.extend_from_slice(events);
    app.client.activate(grant).unwrap();
    attach(&mut app, 320, RED);
    server.call(move |s| assert!(s.workspace_urgent(window_id)));
    check([0xff, 0xb6, 0x42], RED);
    assert_eq!(app.client.keyboard_focus(), None);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn finite_shadow_over_a_live_surface() {
    run(
        "scene::appearance::finite_shadow_over_a_live_surface",
        |runtime, server| {
            scene(
                server,
                SceneProfile {
                    timing: Timing::REDUCED,
                    style: Style {
                        shadow: 18,
                        shadow_alpha: 192,
                        inactive_dim: 0,
                        ..Style::default()
                    },
                },
            );
            let white = [255; 3];
            let mut under = window(runtime, server, 1, "Under", white);
            let base = server.call(|s| owner(s, 1));
            let mut over = window(runtime, server, 1, "Over", BLUE);
            over.expect(Event::KeyboardFocus(true));
            server.call(move |s| {
                let workspace = base.workspace;
                let window = s
                    .workspace_scene()
                    .unwrap()
                    .desktop()
                    .members(workspace)
                    .find(|id| *id != base.window)
                    .unwrap();
                s.workspace_float(
                    Placement { window, workspace },
                    Some(rect(80, 160, 160, 160)),
                )
                .unwrap();
            });
            accept(&mut over, 160, 160, BLUE);
            attach(&mut under, 320, white);
            server.call(move |s| {
                assert_eq!(pixel(s, 1, 220, 360), BLUE);
                // x=120 is the left edge on the 150% head. Physical pixel
                // centers at x=118,106,94 are 1,9,17 logical pixels outside.
                for (x, distance) in [(118, 1.), (106, 9.), (94, 17.)] {
                    let light = 1. - 192. / 255. * (1. - distance / 18_f64).powi(2);
                    let encoded = (255. * (1.055 * light.powf(1. / 2.4) - 0.055)).round() as u8;
                    let actual = pixel(s, 1, x, 360);
                    assert!(
                        actual.into_iter().all(|v| v.abs_diff(encoded) <= 1),
                        "{x}: {actual:?} vs {encoded}"
                    );
                }
                assert_eq!(pixel(s, 1, 92, 360), white);
            });
        },
    );
}
