use super::*;

#[test]
fn negative_edges_have_one_owner_at_both_scales() {
    let left = Rect {
        origin: Point { x: -4, y: -3 },
        size: Size::new(3, 4).unwrap(),
    };
    let right = Rect {
        origin: Point { x: -1, y: -3 },
        ..left
    };
    assert!(!left.contains(right.origin));
    assert!(right.contains(right.origin));
    assert_eq!(left.intersection(right), None);
    for (units, edges) in [(120, [-4, -1, 2]), (180, [-6, -1, 3])] {
        let scale = Scale::new(units).unwrap();
        let a = scale.pixels(left);
        let b = scale.pixels(right);
        assert_eq!(a.right, b.left);
        assert_eq!([a.left, a.right, b.right], edges);
    }
}

#[test]
fn full_coordinate_range_survives_clipping_and_projection() {
    assert_eq!(Size::new(1, 0), None);
    assert_eq!(Size::new(u32::MAX, 1), None);
    assert_eq!(Scale::new(0), None);
    let rect = Rect {
        origin: Point {
            x: i32::MAX,
            y: i32::MIN,
        },
        size: Size::new(i32::MAX as u32, 1).unwrap(),
    };
    assert_eq!(rect.intersection(rect), Some(rect));
    let scale = Scale::new(u32::MAX).unwrap();
    assert_eq!(scale.pixels(rect).right, 153_722_867_173_538_748);
    assert_eq!(scale.edge(i64::MIN), i64::MIN);
    assert_eq!(scale.edge(i64::MAX), i64::MAX);
}

#[test]
fn zoom_stops_at_identity_and_eightfold() {
    let mut zoom = Zoom::default();
    assert_eq!(zoom.decreased(), zoom);
    assert_eq!(
        zoom.view([7, 5], [2.5, 1.75]),
        Some(Magnification::default())
    );
    for (shift, pan) in [(0, [0, 0]), (1, [3, 2]), (2, [8, 5]), (3, [18, 12])] {
        let view = zoom.view([7, 5], [2.5, 1.75]).unwrap();
        assert_eq!((view.shift(), view.pan()), (shift, pan));
        zoom = zoom.increased();
    }
    assert_eq!(zoom.increased(), zoom);
    for shift in (0..3).rev() {
        zoom = zoom.decreased();
        assert_eq!(zoom.view([1, 1], [0.0; 2]).unwrap().shift(), shift);
    }
}

#[test]
fn zoom_hit_tests_match_every_visible_texel() {
    let mut zoom = Zoom::default();
    for factor in [1, 2, 4, 8] {
        for [w, h] in [[1, 1], [7, 5], [4, 9]] {
            for x in [-f64::MAX, 0.0, 0.625, f64::from(w), f64::MAX] {
                for y in [-1.0, 0.0, 0.375, f64::from(h), 99.0] {
                    let view = zoom.view([w, h], [x, y]).unwrap();
                    assert!(view.fits([w, h]));
                    let [px, py] = view.pan();
                    for (anchor, size, pan) in [(x, w, px), (y, h, py)] {
                        let p = anchor.clamp(0.0, f64::from(size));
                        let projected = p * f64::from(factor) - f64::from(pan);
                        assert!((projected - p).abs() <= 0.5);
                    }
                    for row in 0..h {
                        for col in 0..w {
                            let texel = view.source([col, row]);
                            assert_eq!(texel, [(col + px) / factor, (row + py) / factor]);
                            assert!(texel[0] < w && texel[1] < h);
                            let pixel = [f64::from(col) + 0.75, f64::from(row) + 0.25];
                            let source = view.unproject(pixel);
                            assert_eq!(source.map(|p| p.floor() as u32), texel);
                            for axis in 0..2 {
                                assert_eq!(
                                    source[axis] * f64::from(factor) - f64::from(view.pan()[axis]),
                                    pixel[axis]
                                );
                            }
                        }
                    }
                }
            }
        }
        zoom = zoom.increased();
    }
}

#[test]
fn zoom_checks_the_last_pixel_before_narrowing() {
    let zoom = Zoom::default().increased();
    for size in [[0, 1], [1, 0]] {
        assert_eq!(zoom.view(size, [0.0; 2]), None);
        assert!(!Magnification::default().fits(size));
    }
    for invalid in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
        assert_eq!(Zoom::default().view([1, 1], [invalid, 0.0]), None);
        assert_eq!(zoom.view([1, 1], [0.0, invalid]), None);
    }

    let edge = 1_u32 << 31;
    let anchor = [f64::from(edge), 3.0];
    let view = zoom.view([edge, 3], anchor).unwrap();
    assert_eq!(view.source([edge - 1, 2]), [edge - 1, 2]);
    assert!(!view.fits([edge, 2]));
    assert!(!view.fits([edge + 1, 3]));
    assert_eq!(zoom.view([edge + 1, 3], anchor), None);
    assert_eq!(zoom.increased().view([1, edge], [0.0, f64::MAX]), None);
    assert!(zoom.view([u32::MAX, 1], [1.0, 0.0]).is_some());
}
