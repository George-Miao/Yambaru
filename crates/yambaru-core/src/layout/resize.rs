use std::num::NonZeroU32;

use super::{Direction, Layer, Layout, Limits, Mode, Ratio, Slot, Width};
use crate::WindowId;
use crate::geometry::{Point, Rect, Size};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Divider {
    pub left: u32,
    pub space: u32,
}

/// An overlay on one solver input, never a copy of the workspace.
#[derive(Clone, Copy)]
pub(super) enum Edit {
    Current,
    Column {
        window: WindowId,
        width: u32,
        x: i64,
    },
    Split(Ratio),
    Float {
        window: WindowId,
        offset: Rect,
    },
}

/// Immutable press geometry; all subsequent positions are cumulative from
/// this point. The seat separately validates identity and presentation life.
/// Strip constraints and grips use the solver's axes. The accepted slot and
/// pointer positions stay in display coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resize {
    output: Rect,
    slot: Slot,
    canonical_clip: Rect,
    press: Point,
    mode: Mode,
    bounds: Rect,
    limits: Limits,
    divider: Option<Divider>,
    edges: (Direction, Option<Direction>),
}

impl Resize {
    /// Physical edges for the resize guides. A float corner has two;
    /// a tile adjusts only the strip extent or the master-stack divider.
    pub fn edges(self) -> (Direction, Option<Direction>) {
        if self.slot.layer == Layer::Tile {
            (self.mode.direction(self.edges.0), None)
        } else {
            self.edges
        }
    }

    fn edit(self, point: Point) -> Option<Edit> {
        let window = self.slot.window;
        let dx = i64::from(point.x) - i64::from(self.press.x);
        let dy = i64::from(point.y) - i64::from(self.press.y);
        let min = self.limits.min;
        let max = self.limits.max;
        let (first, second) = self.edges;
        if let Some(divider) = self.divider {
            let left = (i64::from(divider.left) + dx).clamp(1, i64::from(divider.space) - 1);
            return Some(Edit::Split(Ratio::new(left as u32, divider.space)?));
        }
        let (rect, dx) = if self.slot.layer == Layer::Tile {
            (self.mode.rect(self.slot.rect), self.mode.orient(dx, dy).0)
        } else {
            (self.slot.rect, dx)
        };
        let width = match first {
            Direction::Left => i64::from(rect.size.width()) - dx,
            Direction::Right => i64::from(rect.size.width()) + dx,
            _ => i64::from(rect.size.width()),
        }
        .clamp(min.width().into(), max.width().into()) as u32;
        let x = if first == Direction::Left {
            rect.right() - i64::from(width)
        } else {
            i64::from(rect.origin.x)
        } - i64::from(self.bounds.origin.x);
        if self.slot.layer == Layer::Tile {
            if width == rect.size.width() {
                return Some(Edit::Current);
            }
            return Some(Edit::Column { window, width, x });
        }
        let vertical = second.unwrap_or(first);
        let top = i64::from(self.bounds.origin.y);
        let height = match vertical {
            Direction::Up => (i64::from(rect.size.height()) - dy).min(rect.bottom() - top),
            Direction::Down => i64::from(rect.size.height()) + dy,
            _ => i64::from(rect.size.height()),
        }
        .clamp(min.height().into(), max.height().into()) as u32;
        let y = if vertical == Direction::Up {
            rect.bottom() - i64::from(height)
        } else {
            i64::from(rect.origin.y)
        } - top;
        let offset = Rect {
            origin: Point {
                x: x.try_into().ok()?,
                y: y.try_into().ok()?,
            },
            size: Size::new(width, height)?,
        };
        Some(Edit::Float { window, offset })
    }
}

/// Distances use the last included unit, so both sides of an odd-sized
/// window have symmetric grip zones. Prefer the leading edge on exact ties.
fn nearest(
    position: i32,
    start: i32,
    span: u32,
    leading: Direction,
    trailing: Direction,
) -> (Direction, u32) {
    let a = position.abs_diff(start);
    let b = span - 1 - a;
    if a <= b { (leading, a) } else { (trailing, b) }
}

impl Layout {
    /// Start on the accepted visible subset of a current placement. Reject
    /// stale geometry, expansion, and master layouts with no divider.
    pub fn begin_resize(&self, output: Rect, slot: Slot, press: Point) -> Option<Resize> {
        let clip = slot.clip?;
        if !clip.contains(press) || !matches!(slot.layer, Layer::Tile | Layer::Float) {
            return None;
        }
        let current = self
            .project(
                output,
                None,
                |_, p| p.visible.then_some(p.limits),
                |id| self.tiles[&id].mapped,
            )
            .ok()?;
        let actual = current
            .plan
            .slots
            .iter()
            .find(|s| s.window == slot.window)?;
        if actual.layer != slot.layer
            || actual.rect != slot.rect
            || actual.clip?.intersection(clip) != Some(clip)
        {
            return None;
        }
        let mut limits = self.placement(slot.window)?.limits;
        let mut divider = None;
        let bounds;
        let edges = if slot.layer == Layer::Float {
            bounds = current.plan.work?;
            let (horizontal, dx) = nearest(
                press.x,
                clip.origin.x,
                clip.size.width(),
                Direction::Left,
                Direction::Right,
            );
            let (vertical, dy) = nearest(
                press.y,
                clip.origin.y,
                clip.size.height(),
                Direction::Up,
                Direction::Down,
            );
            let x = limits.min.width() < limits.max.width();
            let y = limits.min.height() < limits.max.height();
            let corner = dx < clip.size.width().div_ceil(4).min(32)
                && dy < clip.size.height().div_ceil(4).min(32);
            match (x, y) {
                (true, true) if corner => (horizontal, Some(vertical)),
                (true, true) if dy < dx => (vertical, None),
                (true, _) => (horizontal, None),
                (_, true) => (vertical, None),
                _ => return None,
            }
        } else if !self.mode.is_strip() {
            // Only a master-stack divider exposes a tiled grip outside the
            // strip, even when the inactive column has identical geometry.
            bounds = current.view?;
            divider = Some(current.divider?);
            if slot.rect.origin.x == bounds.origin.x {
                (Direction::Right, None)
            } else {
                (Direction::Left, None)
            }
        } else {
            bounds = self.mode.rect(current.view?);
            limits = self.mode.limits(limits);
            let column = &self.strip.columns[self.strip.column(slot.window)?];
            let min = column
                .rows
                .iter()
                .copied()
                .filter(|&id| self.tiled(id))
                .map(|id| {
                    self.mode
                        .limits(self.tiles[&id].placement.limits)
                        .min
                        .width()
                })
                .max()?;
            let max = limits.max.width().min(bounds.size.width());
            if min >= max {
                return None;
            }
            limits.min = Size::new(min, limits.min.height())?;
            limits.max = Size::new(max, limits.max.height())?;
            let clip = self.mode.rect(clip);
            let (position, _) = self.mode.orient(press.x, press.y);
            let (edge, _) = nearest(
                position,
                clip.origin.x,
                clip.size.width(),
                Direction::Left,
                Direction::Right,
            );
            (edge, None)
        };
        Some(Resize {
            output,
            slot,
            canonical_clip: actual.clip?,
            press,
            mode: self.mode,
            bounds,
            limits,
            divider,
            edges,
        })
    }

    fn resized(&self, drag: Resize, point: Point) -> Option<(Slot, Edit)> {
        if self.mode != drag.mode {
            return None;
        }
        let mut edit = drag.edit(point)?;
        let projected = self
            .project_edit(
                drag.output,
                None,
                |_, p| p.visible.then_some(p.limits),
                |id| self.tiles[&id].mapped,
                edit,
            )
            .ok()?;
        let slot = projected
            .plan
            .slots
            .into_iter()
            .find(|s| s.window == drag.slot.window && s.layer == drag.slot.layer)?;
        slot.clip?;
        if matches!(edit, Edit::Split(_)) {
            let divider = projected.divider?;
            edit = Edit::Split(Ratio::new(divider.left, divider.space)?);
        }
        Some((slot, edit))
    }

    /// Return the solver's constrained result, not unconstrained pointer
    /// geometry.
    pub fn preview_resize(&self, drag: Resize, point: Point) -> Option<Slot> {
        Some(self.resized(drag, point)?.0)
    }

    /// Apply only a still-current press. Reversal to the original dimensions
    /// preserves fractional presets, fit mode, float requests and split ratio.
    pub fn resize(&mut self, drag: Resize, point: Point) -> bool {
        if self.begin_resize(drag.output, drag.slot, drag.press) != Some(drag) {
            return false;
        }
        let Some((slot, edit)) = self.resized(drag, point) else {
            return false;
        };
        if slot.rect == drag.slot.rect && slot.clip == Some(drag.canonical_clip) {
            return true;
        }
        match edit {
            Edit::Column { window, width, x } => {
                self.set_width(window, Width::Logical(NonZeroU32::new(width).unwrap()));
                self.strip.anchor = Some((window, x));
                self.strip.pan = Some(0);
                self.strip.pinned = true;
            }
            Edit::Split(ratio) => self.ratio = ratio,
            Edit::Float { window, offset } if self.summoned(window) => {
                self.scratchpad = Some((window, offset));
            }
            Edit::Float { window, offset } => {
                self.placement_mut(window).unwrap().floating = Some(offset)
            }
            Edit::Current => return false,
        }
        true
    }
}
