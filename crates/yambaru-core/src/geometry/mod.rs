//! Signed logical positions and positive surface extents. Keep geometry in
//! logical units until the final projection onto a particular output.

use std::num::NonZeroU32;

mod zoom;

pub use zoom::{Magnification, Zoom};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Size {
    width: u32,
    height: u32,
}

impl Size {
    /// Both dimensions must fit positive signed Wayland surface coordinates.
    pub fn new(width: u32, height: u32) -> Option<Self> {
        let range = 1..=i32::MAX as u32;
        (range.contains(&width) && range.contains(&height)).then_some(Self { width, height })
    }

    pub const fn width(self) -> u32 {
        self.width
    }

    pub const fn height(self) -> u32 {
        self.height
    }
}

/// A half-open rectangle. The exclusive edges need one more bit than the
/// origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rect {
    pub origin: Point,
    pub size: Size,
}

impl Rect {
    pub fn right(self) -> i64 {
        i64::from(self.origin.x) + i64::from(self.size.width)
    }

    pub fn bottom(self) -> i64 {
        i64::from(self.origin.y) + i64::from(self.size.height)
    }

    pub fn contains(self, point: Point) -> bool {
        self.origin.x <= point.x
            && self.origin.y <= point.y
            && i64::from(point.x) < self.right()
            && i64::from(point.y) < self.bottom()
    }

    pub fn intersection(self, other: Self) -> Option<Self> {
        let x = self.origin.x.max(other.origin.x);
        let y = self.origin.y.max(other.origin.y);
        let width = self.right().min(other.right()) - i64::from(x);
        let height = self.bottom().min(other.bottom()) - i64::from(y);
        Some(Self {
            origin: Point { x, y },
            size: Size::new(width.try_into().ok()?, height.try_into().ok()?)?,
        })
    }
}

/// A positive fractional output scale in units of 1/120.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Scale(NonZeroU32);

impl Scale {
    pub fn new(units: u32) -> Option<Self> {
        NonZeroU32::new(units).map(Self)
    }

    pub const fn units(self) -> u32 {
        self.0.get()
    }

    /// Nearest pixel, with exact halves toward positive infinity, even left of
    /// zero. Saturation is only possible for inputs beyond logical Rect edges.
    pub fn edge(self, logical: i64) -> i64 {
        let scaled = i128::from(logical) * i128::from(self.units());
        let pixel = (scaled + 60).div_euclid(120);
        pixel.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    }

    /// Project absolute edges, never rounded origins plus rounded lengths.
    /// Adjacent clips therefore share one pixel boundary at any scale.
    pub fn pixels(self, rect: Rect) -> PixelRect {
        PixelRect {
            left: self.edge(rect.origin.x.into()),
            top: self.edge(rect.origin.y.into()),
            right: self.edge(rect.right()),
            bottom: self.edge(rect.bottom()),
        }
    }
}

/// Half-open physical edges. Subpixel rectangles can collapse to empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PixelRect {
    pub left: i64,
    pub top: i64,
    pub right: i64,
    pub bottom: i64,
}

#[cfg(test)]
mod tests;
