//! Per-output overview zones and one seat's pointer dwell.

use std::time::{Duration, Instant};

use crate::geometry::{Point, Rect};
use crate::{OutputId, WorkspaceId};

const EDGE: i64 = 3;
const HOLD: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Corners(u8);

impl Corners {
    /// Reject unknown names and repeated corners.
    pub fn insert(&mut self, name: &str) -> bool {
        let corner = match name {
            "top-left" => Corner::TopLeft,
            "top-right" => Corner::TopRight,
            "bottom-left" => Corner::BottomLeft,
            "bottom-right" => Corner::BottomRight,
            _ => return false,
        };
        let old = self.0;
        self.0 |= 1 << corner as u8;
        self.0 != old
    }

    /// On tiny outputs, resolve overlapping enabled zones in reading order.
    pub fn at(self, area: Rect, point: Point) -> Option<Corner> {
        if !area.contains(point) {
            return None;
        }
        let left = i64::from(point.x) - i64::from(area.origin.x) < EDGE;
        let top = i64::from(point.y) - i64::from(area.origin.y) < EDGE;
        let right = area.right() - i64::from(point.x) <= EDGE;
        let bottom = area.bottom() - i64::from(point.y) <= EDGE;
        [
            (Corner::TopLeft, top && left),
            (Corner::TopRight, top && right),
            (Corner::BottomLeft, bottom && left),
            (Corner::BottomRight, bottom && right),
        ]
        .into_iter()
        .find_map(|(corner, inside)| {
            (inside && self.0 & (1 << corner as u8) != 0).then_some(corner)
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Hit {
    pub output: OutputId,
    pub workspace: WorkspaceId,
    pub area: Rect,
    pub corner: Corner,
}

/// Keep tracking the occupied zone even after firing or losing admission.
#[derive(Debug, Default)]
pub struct Dwell {
    hover: Option<Hit>,
    deadline: Option<Instant>,
}

impl Dwell {
    /// Only actual pointer motion can start a hold. Report exits as `None`.
    pub fn motion(&mut self, hit: Option<Hit>, allowed: bool, now: Instant) {
        if let Some(next) = hit
            && allowed
            && self
                .hover
                .is_none_or(|old| old.output != next.output || old.corner != next.corner)
        {
            self.deadline = Some(now + HOLD);
        } else if !allowed || self.hover != hit {
            self.cancel();
        }
        self.hover = hit;
    }

    pub fn cancel(&mut self) {
        self.deadline = None;
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Sample passive changes (including initial placement and reload) and
    /// consume a due hold only if its entire original target still matches.
    pub fn update(&mut self, hit: Option<Hit>, allowed: bool, now: Instant) -> Option<OutputId> {
        if !allowed || self.hover != hit {
            self.hover = hit;
            self.cancel();
            return None;
        }
        if now < self.deadline? {
            return None;
        }
        self.cancel();
        Some(hit?.output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Size;

    fn target() -> Hit {
        Hit {
            output: OutputId::new(1, 0, 1),
            workspace: WorkspaceId::new(1, 0, 1),
            area: Rect {
                origin: Point { x: -20, y: -5 },
                size: Size::new(20, 10).unwrap(),
            },
            corner: Corner::TopLeft,
        }
    }

    #[test]
    fn only_configured_three_pixel_squares_inside_the_output_match() {
        let area = target().area;
        let mut corners = Corners::default();
        assert!(!corners.insert("Top-left"));
        for (name, corner, x, y) in [
            ("top-left", Corner::TopLeft, -18, -3),
            ("top-right", Corner::TopRight, -3, -3),
            ("bottom-left", Corner::BottomLeft, -18, 2),
            ("bottom-right", Corner::BottomRight, -3, 2),
        ] {
            let point = Point { x, y };
            assert_eq!(corners.at(area, point), None);
            assert!(corners.insert(name));
            assert!(!corners.insert(name));
            assert_eq!(corners.at(area, point), Some(corner));
        }
        for (x, y) in [(-21, -5), (-20, -6), (0, 4), (-1, 5), (-17, -5), (-1, 1)] {
            assert_eq!(corners.at(area, Point { x, y }), None);
        }
    }

    #[test]
    fn overlapping_zones_clip_to_a_single_extreme_pixel() {
        let area = Rect {
            origin: Point {
                x: i32::MAX,
                y: i32::MIN,
            },
            size: Size::new(1, 1).unwrap(),
        };
        let mut corners = Corners::default();
        corners.insert("bottom-right");
        assert_eq!(corners.at(area, area.origin), Some(Corner::BottomRight));
        corners.insert("top-left");
        assert_eq!(corners.at(area, area.origin), Some(Corner::TopLeft));
    }

    #[test]
    fn clamped_motion_neither_extends_nor_rearms_a_hold() {
        let mut dwell = Dwell::default();
        let hit = Some(target());
        let start = Instant::now();
        let due = start + Duration::from_millis(300);
        let early = due - Duration::from_nanos(1);
        dwell.motion(hit, true, start);
        dwell.motion(hit, true, early);
        assert_eq!(dwell.deadline(), Some(due));
        assert_eq!(dwell.update(hit, true, early), None);
        assert_eq!(dwell.update(hit, true, due), Some(target().output));
        dwell.motion(hit, true, due);
        assert_eq!(dwell.update(hit, true, due + HOLD), None);
        dwell.motion(None, true, due + HOLD);
        dwell.motion(hit, true, due + HOLD);
        assert_eq!(
            dwell.update(hit, true, due + HOLD * 2),
            Some(target().output)
        );
    }

    #[test]
    fn passive_placement_denial_and_cancellation_require_a_new_entry() {
        let mut dwell = Dwell::default();
        let hit = Some(target());
        let now = Instant::now();
        assert_eq!(dwell.update(hit, true, now), None);
        dwell.motion(hit, true, now);
        assert_eq!(dwell.deadline(), None);
        dwell.motion(None, true, now);
        dwell.motion(hit, false, now);
        dwell.motion(hit, true, now);
        assert_eq!(dwell.deadline(), None);
        dwell.motion(None, true, now);
        dwell.motion(hit, true, now);
        dwell.cancel();
        dwell.motion(hit, true, now);
        assert_eq!(dwell.deadline(), None);
        dwell.motion(None, true, now);
        dwell.motion(hit, true, now);
        assert_eq!(dwell.update(hit, false, now + HOLD), None);
        dwell.motion(hit, true, now + HOLD);
        assert_eq!(dwell.deadline(), None);
    }

    #[test]
    fn displacement_to_another_corner_starts_a_full_hold() {
        let mut dwell = Dwell::default();
        let now = Instant::now();
        let next = Some(Hit {
            corner: Corner::TopRight,
            ..target()
        });
        dwell.motion(Some(target()), true, now);
        dwell.motion(next, true, now + HOLD);
        assert_eq!(dwell.update(next, true, now + HOLD), None);
        assert_eq!(
            dwell.update(next, true, now + HOLD * 2),
            Some(target().output)
        );
    }

    #[test]
    fn a_changed_target_cannot_inherit_the_deadline() {
        let now = Instant::now();
        let mut moved = target();
        moved.area.origin.x += 1;
        let switched = Hit {
            workspace: WorkspaceId::new(1, 1, 1),
            ..target()
        };
        let replugged = Hit {
            output: OutputId::new(1, 0, 2),
            ..target()
        };
        for hit in [None, Some(moved), Some(switched), Some(replugged)] {
            let mut dwell = Dwell::default();
            dwell.motion(Some(target()), true, now);
            assert_eq!(dwell.update(hit, true, now + HOLD), None);
            dwell.motion(hit, true, now + HOLD);
            assert_eq!(dwell.deadline(), None);
        }
        for hit in [moved, switched] {
            let mut dwell = Dwell::default();
            dwell.motion(Some(target()), true, now);
            dwell.motion(Some(hit), true, now + HOLD);
            assert_eq!(dwell.deadline(), None);
        }
    }
}
