//! A strip always solves along x, with rows split along y. Exchange the
//! axes only at the boundaries; reservations, floats and input stay physical.

use super::{Direction, Limits, Mode, Point, Rect, Size};

impl Mode {
    pub fn is_strip(self) -> bool {
        matches!(self, Self::Scroll | Self::Vertical)
    }

    pub(super) fn strip_index(self) -> usize {
        usize::from(self == Self::Vertical)
    }

    pub(super) fn orient<T>(self, x: T, y: T) -> (T, T) {
        if self == Self::Vertical {
            (y, x)
        } else {
            (x, y)
        }
    }

    pub(super) fn point(self, point: Point) -> Point {
        let (x, y) = self.orient(point.x, point.y);
        Point { x, y }
    }

    fn size(self, size: Size) -> Size {
        if self == Self::Vertical {
            Size::new(size.height(), size.width()).unwrap()
        } else {
            size
        }
    }

    pub(super) fn rect(self, rect: Rect) -> Rect {
        Rect {
            origin: self.point(rect.origin),
            size: self.size(rect.size),
        }
    }

    pub(super) fn limits(self, limits: Limits) -> Limits {
        Limits {
            min: self.size(limits.min),
            max: self.size(limits.max),
        }
    }

    pub(super) fn direction(self, direction: Direction) -> Direction {
        if self != Self::Vertical {
            return direction;
        }
        match direction {
            Direction::Left => Direction::Up,
            Direction::Right => Direction::Down,
            Direction::Up => Direction::Left,
            Direction::Down => Direction::Right,
        }
    }
}
