use std::path::Path;
use std::time::Duration;

use yambaru::TestInput::Motion;
use yambaru_core::{Placement, Subscription};
use yambaru_wayland::{GraphicsConfig, SceneProfile, Style, Timing, WindowConfig};

use super::{accept, half, owner, rect, scene};
use crate::{BLUE, Client, Event, GREEN, RED, Server, attach, head, pixel, reset, run, window};

fn share(server: &Server, app: &mut Client) -> Placement {
    app.expect(Event::KeyboardFocus(true));
    let placement = server.call(|s| {
        let placement = owner(s, 0);
        let (_, preview) = head(s, 1);
        s.workspace_subscribe(preview, "share", Subscription::Saved)
            .unwrap();
        s.workspace_share(placement.window, "share").unwrap();
        placement
    });
    let preview = app.output();
    app.expect(Event::OutputScale(preview, 2));
    placement
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn committed_style_and_live_preview_reload() {
    run(
        "scene::appearance::committed_style_and_live_preview_reload",
        reload,
    );
}

fn reload(runtime: &Path, server: &Server) {
    const APP: &str = "org.example.Paint";
    let profile = SceneProfile {
        timing: Timing::REDUCED,
        style: Style {
            radius: 0,
            ring: 0,
            shadow: 0,
            preview_dim: 0,
            ..Style::default()
        },
    };
    let config = move |style: Option<Style>| {
        let mut windows = WindowConfig {
            profile,
            ..WindowConfig::default()
        };
        if let Some(style) = style {
            windows
                .appearance
                .try_insert(APP.to_owned(), style)
                .unwrap();
        }
        Some(windows)
    };
    let rounded = Style {
        radius: 40,
        ..profile.style
    };
    server.call(move |s| {
        s.workspace_time(Duration::ZERO).unwrap();
        s.configure_scene(GraphicsConfig::default(), config(Some(rounded)))
            .unwrap();
    });
    let mut app = window(runtime, server, 0, "Paint", RED);
    let placement = share(server, &mut app);
    app.client.set_app_id("org.example.paint");
    attach(&mut app, 320, RED);
    server.input(Motion(400., 200., 1));
    reset(&mut app);

    let square = || {
        server.call(move |s| {
            assert_eq!(owner(s, 0), placement);
            assert_eq!(pixel(s, 0, 310, 470), RED);
            assert_eq!(pixel(s, 1, 465, 705), RED);
        });
    };
    app.client.set_app_id(APP);
    app.sync();
    square();
    // Stay in the same clipped arc without painting the software cursor
    // over the (310, 470) sample.
    server.input(Motion(318., 464., 2));
    let corner = Event::PointerEnter { x: 318., y: 464. };
    app.expect(corner);

    // No buffer attachment or client damage. The stationary pointer leaves
    // when the new corner is displayed, and returns on removal of the rule.
    app.client.surface().commit();
    app.sync();
    app.expect(Event::PointerFocus(None));
    server.call(|s| {
        assert_eq!(pixel(s, 0, 310, 470), pixel(s, 0, 370, 470));
        assert_eq!(pixel(s, 1, 465, 705), pixel(s, 1, 530, 705));
        assert_eq!(pixel(s, 0, 160, 240), RED);
        assert_eq!(pixel(s, 1, 240, 360), RED);
    });

    // Even a rule replacement must use the last committed identity.
    app.client.set_app_id("org.example.paint");
    app.sync();
    server.refresh(move |s| {
        let style = Style {
            opacity: 128,
            preview_dim: 255,
            ..rounded
        };
        s.configure_scene(GraphicsConfig::default(), config(Some(style)))
            .unwrap();
    });
    server.call(|s| {
        half(pixel(s, 0, 160, 240), RED, pixel(s, 0, 370, 240));
        half(pixel(s, 1, 240, 360), [0; 3], pixel(s, 1, 530, 360));
    });
    server.refresh(move |s| {
        s.configure_scene(GraphicsConfig::default(), config(None))
            .unwrap();
    });
    app.expect(corner);
    square();
    app.sync();
    assert!(!app.pending.iter().any(|event| matches!(
        event,
        Event::Configure { .. } | Event::KeyboardFocus(_) | Event::LeftOutput(_)
    )));
}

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
    let window_id = share(server, &mut app).window;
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
