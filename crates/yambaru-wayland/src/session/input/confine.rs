use std::ops::Range;

use smithay::utils::{Logical, Rectangle};
use smithay::wayland::compositor::{RectangleKind, RegionAttributes};

use super::Position;

pub(super) fn clip(
    mut start: Position,
    mut wanted: Position,
    bounds: Rectangle<f64, Logical>,
    input: Option<&RegionAttributes>,
    constraint: Option<&RegionAttributes>,
    inside: impl Fn(Position) -> bool,
) -> Option<Position> {
    let masks = [input, constraint];
    let end = bounds.loc + bounds.size.to_point();
    let cell = |point: Position| {
        if !bounds.contains(point) {
            return None;
        }
        let mut x = bounds.loc.x..end.x;
        let mut y = bounds.loc.y..end.y;
        for mask in masks.into_iter().flatten() {
            let mut inside = false;
            for (op, rect) in &mask.rects {
                let rect = rect.to_f64();
                if rect.contains(point) {
                    inside = matches!(op, RectangleKind::Add);
                }
                // Between consecutive edges no operation can change membership.
                cut(&mut x, point.x, rect.loc.x);
                cut(&mut x, point.x, rect.loc.x + rect.size.w);
                cut(&mut y, point.y, rect.loc.y);
                cut(&mut y, point.y, rect.loc.y + rect.size.h);
            }
            if !inside {
                return None;
            }
        }
        Some((x, y))
    };

    let (mut x, mut y) = cell(start)?;
    let ops: usize = masks.into_iter().flatten().map(|m| m.rects.len()).sum();
    // Rounded window contours are convex. Test the endpoint of each
    // straight leg, not just the destination after sliding around a hole.
    let edge = |mut a: Position, mut b: Position| {
        let origin = a;
        for _ in 0..48 {
            if (a.x - b.x).abs().max((a.y - b.y).abs()) < 1. / 1024. {
                break;
            }
            let mid = Position::from((a.x.midpoint(b.x), a.y.midpoint(b.y)));
            if inside(mid) {
                a = mid;
            } else {
                b = mid;
            }
        }
        // Stay inside even after the client rounds the 24.8 coordinates.
        let snap = |start: f64, value: f64| {
            if start < value {
                ((value * 256.).floor() / 256.).max(start)
            } else {
                ((value * 256.).ceil() / 256.).min(start)
            }
        };
        let fixed = (snap(origin.x, a.x), snap(origin.y, a.y)).into();
        if inside(fixed) && cell(fixed).is_some() {
            fixed
        } else {
            a
        }
    };

    // Bound rescans of client-supplied regions, not the distance travelled. On
    // exhaustion stop at the last proven edge, never skip unvisited cells.
    let mut remaining = 2 + 65_536 / ops.max(1);
    loop {
        if x.contains(&wanted.x) && y.contains(&wanted.y) {
            return Some(if inside(wanted) {
                wanted
            } else {
                edge(start, wanted)
            });
        }
        // Keep the original line across internal seams. Only a collision
        // changes its direction, removing the component normal to the wall.
        let tx = exit(&x, start.x, wanted.x);
        let ty = exit(&y, start.y, wanted.y);
        let t = tx.min(ty);
        let (near_x, far_x) = contact(&x, start.x, wanted.x, t, tx == t);
        let (near_y, far_y) = contact(&y, start.y, wanted.y, t, ty == t);
        let near = Position::from((near_x, near_y));
        if !inside(near) {
            return Some(edge(start, near));
        }
        if remaining == 0 {
            return Some(near);
        }
        remaining -= 1;

        let (slide_x, slide_y) = if tx == ty {
            // A shared corner alone cannot join two islands.
            let along_x = cell((far_x, near_y).into()).is_some();
            let along_y = cell((near_x, far_y).into()).is_some();
            if !along_x && !along_y {
                return Some(near);
            }
            (along_x, along_y)
        } else {
            (ty < tx, tx < ty)
        };
        if let Some(next) = cell((far_x, far_y).into()) {
            (x, y) = next;
            continue;
        }
        if slide_x && slide_y {
            // Head-on contact with the corner of a hole has no unique tangent.
            return Some(near);
        }
        start = near;
        if slide_x {
            wanted.y = near.y;
        } else {
            wanted.x = near.x;
        }
    }
}

fn cut(span: &mut Range<f64>, point: f64, edge: f64) {
    if edge <= point {
        span.start = span.start.max(edge);
    } else {
        span.end = span.end.min(edge);
    }
}

fn exit(span: &Range<f64>, start: f64, wanted: f64) -> f64 {
    let edge = if wanted < span.start {
        span.start
    } else if wanted >= span.end {
        span.end
    } else {
        return f64::INFINITY;
    };
    (edge - start) / (wanted - start)
}

// Stop on the nearest in-bounds Wayland 24.8 coordinate, without pushing an
// already closer pointer backwards or leaving a fractional projection clip.
fn stop(span: &Range<f64>, start: f64, wanted: f64) -> f64 {
    if wanted >= span.end {
        let last = ((span.end * 256.0).ceil() - 1.0) / 256.0;
        last.max(start).max(span.start)
    } else if wanted < span.start {
        let first = (span.start * 256.0).ceil() / 256.0;
        first.min(start).min(span.end.next_down())
    } else {
        wanted
    }
}

// Return a safe stop and a probe across the edge. On the other axis use the
// actual intersection, guarding against rounding into a neighboring cell.
fn contact(span: &Range<f64>, start: f64, wanted: f64, t: f64, crossing: bool) -> (f64, f64) {
    if !crossing {
        let at = (start + (wanted - start) * t).clamp(span.start, span.end.next_down());
        return (at, at);
    }
    let across = if wanted < span.start {
        span.start.next_down()
    } else {
        span.end
    };
    (stop(span, start, wanted), across)
}

#[cfg(test)]
mod tests {
    use smithay::utils::{Logical, Rectangle};
    use smithay::wayland::compositor::RectangleKind::{Add, Subtract};
    use smithay::wayland::compositor::RegionAttributes;

    use super::Position;

    fn clip(
        start: Position,
        wanted: Position,
        bounds: Rectangle<f64, Logical>,
        input: Option<&RegionAttributes>,
        constraint: Option<&RegionAttributes>,
    ) -> Option<Position> {
        super::clip(start, wanted, bounds, input, constraint, |_| true)
    }

    const STEP: f64 = 1.0 / 256.0;

    fn bounds() -> Rectangle<f64, Logical> {
        Rectangle::from_size((100.0, 100.0).into())
    }

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn fractional_bounds_keep_subpixel_motion_and_slide_on_both_edges() {
        let bounds = Rectangle::new((0.125, 1.25).into(), (12.5, 8.0).into());
        let start = (6.5, 4.25).into();
        let right = clip(start, (100.0, 5.75).into(), bounds, None, None).unwrap();
        assert_eq!(right, (12.625 - STEP, 5.75).into());
        let left = clip(right, (-20.0, 3.125).into(), bounds, None, None).unwrap();
        assert_eq!(left, (0.125, 3.125).into());
        assert_eq!(
            clip(left, (-1.0, left.y).into(), bounds, None, None),
            Some(left)
        );
        assert_eq!(clip((12.625, 2.0).into(), start, bounds, None, None), None);
    }

    #[test]
    fn a_valid_destination_cannot_jump_a_gap_in_either_direction() {
        let islands = RegionAttributes {
            rects: vec![(Add, rect(0, 0, 30, 100)), (Add, rect(31, 0, 69, 100))],
        };
        let left = (1.0, 7.0).into();
        let right = (98.0, 7.0).into();
        assert_eq!(
            clip(left, right, bounds(), None, Some(&islands)),
            Some((30.0 - STEP, 7.0).into())
        );
        assert_eq!(
            clip(right, left, bounds(), None, Some(&islands)),
            Some((31.0, 7.0).into())
        );
    }

    #[test]
    fn restored_bridge_obeys_both_committed_masks() {
        let input = RegionAttributes {
            rects: vec![
                (Add, rect(0, 0, 100, 100)),
                (Subtract, rect(20, 0, 30, 100)),
                (Add, rect(20, 10, 30, 5)),
            ],
        };
        let region = RegionAttributes {
            rects: vec![(Add, rect(0, 0, 70, 100))],
        };
        let move_from = |p: (f64, f64)| {
            clip(
                p.into(),
                (80.0, 10.0).into(),
                bounds(),
                Some(&input),
                Some(&region),
            )
        };
        assert_eq!(move_from((5.0, 10.0)), Some((70.0 - STEP, 10.0).into()));
        assert_eq!(move_from((25.0, 15.0)), None);
        assert_eq!(move_from((70.0, 10.0)), None);
    }

    #[test]
    fn diagonal_hits_the_first_wall_then_slides_only_until_the_next_hole() {
        let mask = RegionAttributes {
            rects: vec![
                (Add, rect(0, 0, 100, 100)),
                (Subtract, rect(30, 20, 10, 20)),
                (Subtract, rect(25, 45, 10, 5)),
            ],
        };
        let start = (10.0, 15.0).into();
        let wanted = (90.0, 55.0).into();
        let end = clip(start, wanted, bounds(), Some(&mask), None).unwrap();
        assert_eq!(end, (30.0 - STEP, 45.0 - STEP).into());
        let down = clip(end, (end.x, 99.0).into(), bounds(), Some(&mask), None);
        assert_eq!(down, Some(end));
        let across = clip(end, (34.5, 99.0).into(), bounds(), Some(&mask), None);
        assert_eq!(across, Some((34.5, 45.0 - STEP).into()));
    }

    #[test]
    fn moving_up_across_an_internal_seam_still_hits_the_bottom_of_a_hole() {
        let mask = RegionAttributes {
            rects: vec![
                (Add, rect(0, 60, 100, 40)),
                (Add, rect(0, 0, 100, 60)),
                (Subtract, rect(30, 30, 20, 10)),
            ],
        };
        let start = (70.0, 90.0).into();
        let end = clip(start, (20.0, 10.0).into(), bounds(), None, Some(&mask));
        assert_eq!(end, Some((20.0, 40.0).into()));
    }

    #[test]
    fn crossing_a_corner_requires_an_open_side() {
        let mut mask = RegionAttributes {
            rects: vec![(Add, rect(0, 0, 10, 10)), (Add, rect(10, 10, 10, 10))],
        };
        let a = (2.0, 2.0).into();
        let b = (15.0, 15.0).into();
        assert_eq!(
            clip(a, b, bounds(), None, Some(&mask)),
            Some((10.0 - STEP, 10.0 - STEP).into())
        );
        assert_eq!(
            clip(b, a, bounds(), None, Some(&mask)),
            Some((10.0, 10.0).into())
        );
        mask.rects.push((Add, rect(0, 10, 10, 10)));
        assert_eq!(clip(a, b, bounds(), None, Some(&mask)), Some(b));
    }

    #[test]
    fn large_motion_does_not_skip_a_thin_subtraction() {
        let bounds = Rectangle::from_size((2_000_000.0, 100.0).into());
        let mask = RegionAttributes {
            rects: vec![
                (Add, rect(0, 0, 2_000_000, 100)),
                (Subtract, rect(999_999, 1, 1, 98)),
            ],
        };
        let start = (5.0, 30.0).into();
        let end = clip(start, (1e12, 75.0).into(), bounds, None, Some(&mask));
        assert_eq!(end, Some((999_999.0 - STEP, 75.0).into()));
    }
}
