use yambaru_core::geometry::Zoom;
use yambaru_render::{Damage, WindowScene};

use super::fill;
use crate::{
    Draw, Error, Format, Frame, Layout, Output, Plan, Renderer, plan, renderer, solid, wait,
};

#[test]
#[ignore = "requires isolated Lavapipe"]
fn resolve_samples_exact_texels_and_dithers_at_display_pixels() {
    let mut r = renderer();
    let size = [9, 7];
    let upload = |r: &Renderer, pixels: &[[u8; 4]; 63]| {
        r.upload(
            Layout {
                size,
                offset: 0,
                stride: 36,
                format: Format::Xrgb8888,
            },
            pixels.as_flattened(),
        )
        .unwrap()
    };
    let pattern = std::array::from_fn(|i| [(i * 3) as u8, (i * 7) as u8, (i * 23) as u8, 255]);
    let background = upload(&r, &pattern);
    let marker = [33, 188, 201, 255];
    let cursor = solid(&r, marker);
    let draws = [Draw::new(&background, [0; 2])];
    let desktop = Plan {
        cursor: Some(Draw::new(&cursor, [4, 3])),
        ..plan(size, &draws)
    };
    let double = Zoom::default().increased();
    let quad = double.increased();
    for target in [Output::SDR, Output::hdr10(203, 1000).unwrap()] {
        let original = r.resolve(desktop, target, 7).unwrap();
        let packed = if target == Output::SDR {
            Frame::xrgb8888
        } else {
            Frame::xrgb2101010
        };
        for (zoom, anchor, k, [px, py]) in [
            (double, [3., 5.], 2, [3, 5]),
            (quad, [0., 0.], 4, [0, 0]),
            (quad.increased(), [9., 7.], 8, [63, 49]),
        ] {
            let scene = WindowScene {
                magnification: zoom.view(size, anchor).unwrap(),
                ..Default::default()
            };
            let display = r.windows(desktop, target, 7, scene).unwrap();
            // Expand the input codes before an ordinary resolve so every
            // expected pixel sees its own destination dither threshold.
            let expanded = std::array::from_fn(|i| {
                let x = (i % 9 + px) / k;
                let y = (i / 9 + py) / k;
                if [x, y] == [4, 3] {
                    marker
                } else {
                    pattern[9 * y + x]
                }
            });
            let expected = upload(&r, &expanded);
            let reference = r
                .resolve(plan(size, &[Draw::new(&expected, [0; 2])]), target, 7)
                .unwrap();
            wait(&reference);
            assert_eq!(
                packed(&display).unwrap().unwrap(),
                packed(&reference).unwrap().unwrap(),
                "{target:?} at {k}x"
            );
            assert_eq!(
                display.pixels().unwrap().unwrap(),
                original.pixels().unwrap().unwrap()
            );
        }
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn view_changes_repack_history_and_stable_damage_tracks_visible_texels() {
    let mut r = renderer();
    let white = solid(&r, [255; 4]);
    let size = [9, 7];
    let full = [0, 0, 9, 7];
    let original = r
        .windows(
            Plan {
                readback: false,
                ..plan(size, &[fill(&white, size)])
            },
            Output::SDR,
            0,
            WindowScene::default(),
        )
        .unwrap();
    // No draws: a damaged region clears to black, and all white pixels
    // must come from retained, unmagnified light.
    let mut update = |frame: &Frame, magnification, rect| {
        let previous = frame.history().unwrap();
        r.windows(
            Plan {
                readback: false,
                ..plan(size, &[])
            },
            Output::SDR,
            0,
            WindowScene {
                magnification,
                damage: Some(Damage {
                    previous: &previous,
                    rect,
                }),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let double = Zoom::default().increased();
    let view = double.view(size, [3., 1.]).unwrap();
    let edge = double.view(size, [9., 7.]).unwrap();
    let zoomed = update(&original, view, [0; 4]);
    let visible = update(&zoomed, view, [1, 1, 3, 3]);
    let hidden = update(&visible, view, [7, 5, 9, 7]);
    let panned = update(&hidden, edge, [0; 4]);
    let reset = update(&panned, Default::default(), [0; 4]);
    wait(&reset);
    let check = |frame: &Frame, repaint, holes: &[[usize; 4]]| {
        assert_eq!(frame.repaint(), repaint);
        let pixels = frame.xrgb8888().unwrap().unwrap();
        let background = original.xrgb8888().unwrap().unwrap();
        for (i, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (i % 9, i / 9);
            if holes
                .iter()
                .any(|&[l, t, r, b]| (l..r).contains(&x) && (t..b).contains(&y))
            {
                assert_eq!(pixel, &[0, 0, 0, 255], "({x},{y})");
            } else {
                assert_eq!(pixel, &background[4 * i..4 * i + 4], "({x},{y})");
            }
        }
    };
    check(&zoomed, full, &[]);
    check(&visible, [0, 1, 3, 5], &[[0, 1, 3, 5]]);
    check(&hidden, [0; 4], &[[0, 1, 3, 5]]);
    check(&panned, full, &[[5, 3, 9, 7]]);
    check(&reset, full, &[[1, 1, 3, 3], [7, 5, 9, 7]]);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn rejects_out_of_bounds_views_and_keeps_captures_unmagnified() {
    let mut r = renderer();
    let white = solid(&r, [255; 4]);
    let size = [5, 3];
    let draws = [Draw::new(&white, [0; 2])];
    let desktop = Plan {
        readback: false,
        ..plan(size, &draws)
    };
    let double = Zoom::default().increased();
    let scene = WindowScene {
        magnification: double.view(size, [0., 0.]).unwrap(),
        ..Default::default()
    };
    let oversized = WindowScene {
        magnification: double.view([8, 3], [8., 0.]).unwrap(),
        ..scene
    };
    assert!(matches!(
        r.windows(desktop, Output::SDR, 0, oversized),
        Err(Error::InvalidLayout)
    ));
    assert!(matches!(
        r.windows(desktop, Output::CAPTURE, 0, scene),
        Err(Error::InvalidLayout)
    ));
    let display = r.windows(desktop, Output::SDR, 0, scene).unwrap();
    let history = display.history().unwrap();
    let capture = r
        .windows(
            desktop,
            Output::CAPTURE,
            0,
            WindowScene {
                damage: Some(Damage {
                    previous: &history,
                    rect: [0; 4],
                }),
                ..Default::default()
            },
        )
        .unwrap();
    wait(&capture);
    assert!(capture.history().is_none());
    assert_eq!(capture.repaint(), [0, 0, 5, 3]);
    let bytes = capture.xrgb8888().unwrap().unwrap();
    assert!(bytes[0] > 220);
    assert!(
        bytes[4..]
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [0, 0, 0, 255])
    );
}
