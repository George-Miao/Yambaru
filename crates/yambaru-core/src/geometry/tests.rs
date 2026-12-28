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
