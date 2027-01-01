use yambaru_color::Color;
use yambaru_color::style::Role;
use yambaru_render::{Format, Layout};

use super::{
    Draw, Error, Output, Panel, Plan, Style, Window, WindowScene, plan, renderer, solid, wait,
};

#[test]
#[ignore = "requires isolated Lavapipe"]
fn moving_linear_page_matches_live_windows_below_glass_and_overlays() {
    let mut renderer = renderer();
    let layout = Layout {
        format: Format::Argb8888,
        size: [2, 2],
        stride: 8,
        offset: 0,
    };
    let first = renderer
        .upload(
            layout,
            &[
                20, 100, 0, 128, 32, 0, 195, 255, 15, 40, 5, 96, 48, 130, 24, 255,
            ],
        )
        .unwrap();
    let second = renderer.upload(layout, &[255; 16]).unwrap();
    let size = [54, 40];
    let display = Output::sdr(325).unwrap();
    let plan = Plan {
        readback: false,
        ..plan(size, &[])
    };
    let draws = |dy| {
        [
            Draw {
                size: [23, 28],
                ..Draw::new(&first, [2, 6 + dy])
            },
            Draw {
                size: [23, 28],
                color: Color::PQ,
                ..Draw::new(&second, [29, 6 + dy])
            },
        ]
    };
    let windows = |dy: f32| {
        [2., 29.].map(|x| Window {
            bounds: [x, 6. + dy, x + 23., 34. + dy],
            style: Style {
                radius: 5,
                ring: 2,
                shadow: 6,
                ..Style::default()
            },
            role: if x == 2. {
                Role::Inactive
            } else {
                Role::Active
            },
            ..Window::plain(usize::from(x != 2.), 1, [0., dy, 54., 40. + dy])
        })
    };
    let page = renderer
        .page(
            Plan {
                draws: &draws(0),
                ..plan
            },
            display,
            &windows(0.),
            false,
        )
        .unwrap();
    assert!(
        !page.is_owned(),
        "a display page must not become a close snapshot"
    );
    let view = WindowScene::default();
    let local = Plan {
        draws: &[Draw::new(&page, [0, 0])],
        ..plan
    };
    assert!(matches!(
        renderer.windows(local, Output::SDR, 0, view),
        Err(Error::InvalidLayout)
    ));
    assert!(matches!(
        renderer.windows(local, Output::CAPTURE, 0, view),
        Err(Error::InvalidLayout)
    ));
    assert!(matches!(
        renderer.mirror(local, display, 0, view),
        Err(Error::InvalidLayout)
    ));
    let overlay = Draw {
        overlay: true,
        size: [5, 3],
        ..Draw::new(&first, [8, 11])
    };
    let mut results = Vec::new();
    for (index, dy) in [-9, 7].into_iter().enumerate() {
        let scene = WindowScene {
            panel: Some(Panel {
                origin: [1, 2],
                size: [45, 12],
                seconds: index as f32,
                progress: 0.5,
            }),
            ..view
        };
        let plan = Plan {
            readback: true,
            ..plan
        };
        let [left, right] = draws(dy);
        let live = renderer
            .windows(
                Plan {
                    draws: &[left, right, overlay],
                    ..plan
                },
                display,
                0,
                WindowScene {
                    windows: &windows(dy as f32),
                    ..scene
                },
            )
            .unwrap();
        let cached = renderer
            .windows(
                Plan {
                    draws: &[Draw::new(&page, [0, dy]), overlay],
                    ..plan
                },
                display,
                0,
                scene,
            )
            .unwrap();
        results.push((live, cached));
    }
    // Both consumers must retain the page independently of its creator.
    drop(page);
    for (live, cached) in results {
        wait(&live);
        wait(&cached);
        let pixels = live.pixels().unwrap().unwrap();
        assert!(pixels.iter().any(|p| p[0].to_f32() > 10.));
        assert_eq!(pixels, cached.pixels().unwrap().unwrap());
        assert_eq!(live.xrgb8888().unwrap(), cached.xrgb8888().unwrap());
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn page_cannot_erase_hdr_light_behind_nearly_opaque_layers() {
    let mut renderer = renderer();
    let white = solid(&renderer, [255; 4]);
    let black = solid(&renderer, [0, 0, 0, 254]);
    let bright = Draw {
        color: Color::PQ,
        ..Draw::new(&white, [0, 0])
    };
    let dark = Draw::new(&black, [0, 0]);
    let output = Output::SDR;
    let scene = WindowScene::default();
    let live = renderer
        .windows(plan([1, 1], &[bright, dark, dark]), output, 0, scene)
        .unwrap();
    wait(&live);
    assert!(live.pixels().unwrap().unwrap()[0][0].to_f32() > 0.);
    let page = renderer
        .page(
            Plan {
                readback: false,
                ..plan([1, 1], &[dark, dark])
            },
            output,
            &[],
            false,
        )
        .unwrap();
    let flattened = Draw::new(&page, [0, 0]);
    assert!(matches!(
        renderer.windows(plan([1, 1], &[bright, flattened]), output, 0, scene),
        Err(Error::InvalidLayout)
    ));
    let layer = renderer
        .page(
            Plan {
                readback: false,
                ..plan([1, 1], &[dark, dark])
            },
            output,
            &[],
            true,
        )
        .unwrap();
    let cached = renderer
        .windows(
            plan([1, 1], &[bright, Draw::new(&layer, [0, 0])]),
            output,
            0,
            scene,
        )
        .unwrap();
    wait(&cached);
    let actual = cached.pixels().unwrap().unwrap()[0][0].to_f32();
    let expected = live.pixels().unwrap().unwrap()[0][0].to_f32();
    assert!(
        actual > 0. && (actual - expected).abs() < expected * 0.01,
        "{actual} versus {expected}"
    );
    assert_eq!(cached.xrgb8888().unwrap(), live.xrgb8888().unwrap());

    let opaque = solid(&renderer, [0, 0, 0, 255]);
    let nearly = Draw {
        opacity: 1. - 1. / 8192.,
        ..Draw::new(&opaque, [0, 0])
    };
    let dim = [0, 1].map(|i| Window {
        style: Style {
            backdrop_dim: 246,
            radius: 0,
            ring: 0,
            shadow: 0,
            ..Style::default()
        },
        ..Window::plain(i, 1, [0., 0., 1., 1.])
    });
    for (draw, groups) in [(nearly, &[][..]), (dark, &dim[..])] {
        let mut over = dim;
        for w in &mut over {
            w.first += 1;
        }
        let live = renderer
            .windows(
                plan([1, 1], &[bright, draw, draw]),
                output,
                0,
                WindowScene {
                    windows: &over[..groups.len()],
                    ..scene
                },
            )
            .unwrap();
        wait(&live);
        assert!(live.pixels().unwrap().unwrap()[0][0].to_f32() > 0.);
        assert!(matches!(
            renderer.page(
                Plan {
                    readback: false,
                    ..plan([1, 1], &[draw, draw])
                },
                output,
                groups,
                true
            ),
            Err(Error::Busy)
        ));
    }

    let dark = solid(&renderer, [0, 0, 0, 252]);
    let stack = [Draw::new(&dark, [0, 0]); 4];
    let live = renderer
        .windows(
            plan([1, 1], &[bright, stack[0], stack[1], stack[2], stack[3]]),
            output,
            0,
            scene,
        )
        .unwrap();
    wait(&live);
    assert!(live.pixels().unwrap().unwrap()[0][0].to_f32() > 0.);
    assert!(matches!(
        renderer.page(
            Plan {
                readback: false,
                ..plan([1, 1], &stack)
            },
            output,
            &[],
            true
        ),
        Err(Error::Busy)
    ));
}
