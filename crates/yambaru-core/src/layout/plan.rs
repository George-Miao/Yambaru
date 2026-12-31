use super::Mode;
use crate::WindowId;
use crate::geometry::{Point, Rect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub window: WindowId,
    pub direction: Direction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    Tile,
    Float,
    Maximized,
    Fullscreen,
}

/// Only a mapped tab participates in cycling. A provisional toplevel
/// still needs a configure but cannot displace the displayed member.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Hidden,
    Active { position: u32, count: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub window: WindowId,
    pub layer: Layer,
    pub tab: Option<Tab>,

    /// Requested logical placement, including any offscreen portion.
    pub rect: Rect,

    /// Intersected with both its cell and the view. None means fully clipped.
    pub clip: Option<Rect>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub mode: Mode,

    /// After panel reservations, before gaps. None if panels consume the
    /// output.
    pub work: Option<Rect>,

    /// Back to front: ordinary windows or one expansion, pins, scratchpad.
    pub slots: Vec<Slot>,
}

impl Plan {
    /// Use unclipped centers so keyboard focus can reveal an offscreen column.
    /// In a strip or deck, move sideways one column at a time. Within that
    /// column and elsewhere, prefer the same lane, then the nearest center.
    pub fn neighbor(&self, window: WindowId, direction: Direction) -> Option<WindowId> {
        let index = self.slots.iter().position(|slot| slot.window == window)?;
        let source = self.slots[index];
        let direction = self.mode.direction(direction);
        if source.tab == Some(Tab::Hidden) {
            return None;
        }
        if source.tab.is_some() && matches!(direction, Direction::Up | Direction::Down) {
            // Every tab in this column has the same origin, even if
            // different size limits restrict its width or height.
            let mut siblings = self.slots[index + 1..]
                .iter()
                .chain(&self.slots[..index])
                .filter(|other| {
                    other.tab == Some(Tab::Hidden) && other.rect.origin == source.rect.origin
                });
            let next = if direction == Direction::Up {
                siblings.next_back()
            } else {
                siblings.next()
            };
            return next.map(|slot| slot.window);
        }
        // A one-unit deck projects both lanes at the same origin. The
        // other side has no center to score until focus reveals it.
        if self.mode == Mode::Deck
            && source.layer == Layer::Tile
            && source.clip.is_some()
            && matches!(
                (source.tab, direction),
                (None, Direction::Right) | (Some(_), Direction::Left)
            )
            && let Some(other) = self.slots.iter().find(|slot| {
                slot.layer == Layer::Tile
                    && slot.rect.origin.x == source.rect.origin.x
                    && slot.clip.is_none()
                    && slot.tab != Some(Tab::Hidden)
                    && slot.tab.is_some() != source.tab.is_some()
            })
        {
            return Some(other.window);
        }
        if self.mode == Mode::Monocle && source.layer == Layer::Tile {
            // No geometric distance separates the stacked tiles. Rotate
            // around the presented source, ignoring floats and the source.
            let mut others = self.slots[index + 1..]
                .iter()
                .chain(&self.slots[..index])
                .filter(|slot| slot.layer == Layer::Tile);
            let sibling = match direction {
                Direction::Left => others.next_back(),
                Direction::Right => others.next(),
                Direction::Up | Direction::Down => None,
            };
            if let Some(slot) = sibling {
                return Some(slot.window);
            }
        }
        let axes = |r: Rect| {
            let r = self.mode.rect(r);
            let x = i64::from(r.origin.x);
            let y = i64::from(r.origin.y);
            let cx = x + r.right();
            let cy = y + r.bottom();
            match direction {
                Direction::Left => (-cx, y, r.bottom()),
                Direction::Right => (cx, y, r.bottom()),
                Direction::Up => (-cy, x, r.right()),
                Direction::Down => (cy, x, r.right()),
            }
        };
        // A split clips oversized clients to disjoint cells. Their raw
        // requested centers can extend beyond the next sibling's center.
        let bounds = |slot: &Slot| {
            if matches!(self.mode, Mode::Split | Mode::Deck) {
                slot.clip
            } else {
                Some(slot.rect)
            }
        };
        let (center, low, high) = axes(bounds(&source)?);
        let banded =
            (self.mode.is_strip() || self.mode == Mode::Deck) && source.layer == Layer::Tile;
        let leading = |slot: &Slot| self.mode.point(slot.rect.origin).x;
        let x = leading(&source);
        let band = if !banded {
            None
        } else if matches!(direction, Direction::Up | Direction::Down) {
            // Size caps can put the center of another band farther along
            // this axis even though the source is already the last row.
            Some(x)
        } else {
            self.slots
                .iter()
                .filter(|slot| slot.layer == Layer::Tile && slot.tab != Some(Tab::Hidden))
                .map(leading)
                .filter(|&other| {
                    if direction == Direction::Left {
                        other < x
                    } else {
                        other > x
                    }
                })
                .min_by_key(|other| x.abs_diff(*other))
        };
        self.slots
            .iter()
            .filter(|slot| slot.tab != Some(Tab::Hidden))
            .filter(|slot| !banded || slot.layer != Layer::Tile || Some(leading(slot)) == band)
            .filter(|slot| self.mode != Mode::Monocle || slot.clip.is_some())
            .filter_map(|slot| {
                let (other, start, end) = axes(bounds(slot)?);
                (other > center).then_some((
                    start >= high || end <= low,
                    other - center,
                    (start + end).abs_diff(low + high),
                    slot.window,
                ))
            })
            .min()
            .map(|(_, _, _, id)| id)
    }

    /// Insertion zones belong only to the frontmost visible tile at the point.
    /// In a strip the outer quarters create columns and the middle splits rows.
    /// Recursive splits use the nearest edge. In flat orders, top and bottom
    /// halves insert before and after.
    pub fn target_at(&self, point: Point) -> Option<Target> {
        self.slots
            .iter()
            .rev()
            .find(|s| s.visible().is_some_and(|r| r.contains(point)))?
            .target_at(self.mode, point)
    }
}

impl Slot {
    pub fn tab_position(self) -> Option<(u32, u32)> {
        match self.tab? {
            Tab::Active { position, count } if count > 1 => Some((position, count)),
            Tab::Active { .. } | Tab::Hidden => None,
        }
    }

    fn visible(self) -> Option<Rect> {
        self.rect.intersection(self.clip?)
    }

    /// Resolve the same insertion zones on a single accepted, possibly
    /// transformed or partially cropped, presentation.
    pub fn target_at(self, mode: Mode, point: Point) -> Option<Target> {
        self.target_in(mode, point, self.visible()?)
    }

    pub(crate) fn drop_at(self, mode: Mode, point: Point) -> Option<(Target, Rect)> {
        let clip = self.visible()?;
        let target = self.target_in(mode, point, clip)?;
        let guide = Self::edge(clip, target.direction, mode == Mode::Split)?;
        Some((target, guide))
    }

    fn target_in(self, mode: Mode, point: Point, clip: Rect) -> Option<Target> {
        if self.layer != Layer::Tile || !clip.contains(point) {
            return None;
        }
        let clip = mode.rect(clip);
        let point = mode.point(point);
        let x = i64::from(point.x) - i64::from(clip.origin.x);
        let y = i64::from(point.y) - i64::from(clip.origin.y);
        let width = i64::from(clip.size.width());
        let height = i64::from(clip.size.height());
        let direction = if mode == Mode::Split {
            // Measure to the last included unit, as for resize grips.
            // Ties prefer the horizontal axis, then its leading edge.
            [
                (x, Direction::Left),
                (width - 1 - x, Direction::Right),
                (y, Direction::Up),
                (height - 1 - y, Direction::Down),
            ]
            .into_iter()
            .min_by_key(|&(distance, _)| distance)?
            .1
        } else if mode.is_strip() && x * 4 < width {
            Direction::Left
        } else if mode.is_strip() && x * 4 >= width * 3 {
            Direction::Right
        } else if y * 2 < height {
            Direction::Up
        } else {
            Direction::Down
        };
        Some(Target {
            window: self.window,
            direction: mode.direction(direction),
        })
    }

    /// The indicated edge is drawn inside the same half-open visible bounds
    /// as the hit, never on a neighboring tile.
    pub fn guide(self, direction: Direction) -> Option<Rect> {
        if !matches!(self.layer, Layer::Tile | Layer::Float) {
            return None;
        }
        Self::edge(self.visible()?, direction, false)
    }

    pub(super) fn edge(mut area: Rect, direction: Direction, split: bool) -> Option<Rect> {
        let width = area.size.width();
        let height = area.size.height();
        let extent = |span: u32| match (split, direction) {
            (false, _) => span.min(3),
            (true, Direction::Left | Direction::Up) => (span / 2).max(1),
            (true, Direction::Right | Direction::Down) => span.div_ceil(2),
        };
        let (w, h) = match direction {
            Direction::Left | Direction::Right => (extent(width), height),
            Direction::Up | Direction::Down => (width, extent(height)),
        };
        match direction {
            Direction::Right => area.origin.x = (area.right() - i64::from(w)).try_into().ok()?,
            Direction::Down => area.origin.y = (area.bottom() - i64::from(h)).try_into().ok()?,
            Direction::Left | Direction::Up => {}
        }
        area.size = crate::geometry::Size::new(w, h)?;
        Some(area)
    }
}
