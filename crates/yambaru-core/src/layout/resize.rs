use std::num::NonZeroU32;

use super::split::Cut;
use super::{Direction, Layer, Layout, Limits, Mode, Ratio, Slot, Width};
use crate::WindowId;
use crate::geometry::{Point, Rect, Size};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Divider {
    pub left: u32,
    pub space: u32,
    pub revision: u64,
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
    Masters {
        window: WindowId,
        count: usize,
        ratio: Ratio,
    },
    Grip {
        window: WindowId,
        press: Point,
        clip: Rect,
    },
    Fork {
        index: usize,
        ratio: Ratio,
    },
    Float {
        window: WindowId,
        offset: Rect,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Grip {
    Float(Direction, Option<Direction>),
    Strip(Direction),
    Master(Divider),
    Fork(Cut),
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
    grip: Grip,
}

/// A fixed-size row still has clickable edges. It cannot supply a drag
/// grip, but another member of its column may respond to a fit toggle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResizePress {
    Adjustable(Resize),
    Fixed {
        clip: Rect,
        bounds: Rect,
        limits: Limits,
        minimum: u32,
    },
}

impl ResizePress {
    pub(crate) fn grip(self) -> Option<Resize> {
        match self {
            Self::Adjustable(grip) => Some(grip),
            Self::Fixed { .. } => None,
        }
    }

    pub(crate) fn clip(self) -> Rect {
        match self {
            Self::Adjustable(grip) => grip.canonical_clip,
            Self::Fixed { clip, .. } => clip,
        }
    }
}

impl Resize {
    /// Physical edges for the resize guides. A float corner has two;
    /// a tile adjusts one strip extent or one visible divider.
    pub fn edges(self) -> (Direction, Option<Direction>) {
        match self.grip {
            Grip::Float(first, second) => (first, second),
            Grip::Strip(edge) => (self.mode.direction(edge), None),
            Grip::Master(_) if self.slot.rect.origin.x == self.bounds.origin.x => {
                (Direction::Right, None)
            }
            Grip::Master(_) => (Direction::Left, None),
            Grip::Fork(cut) => (cut.edge, None),
        }
    }

    fn edit(self, point: Point) -> Option<Edit> {
        let window = self.slot.window;
        let dx = i64::from(point.x) - i64::from(self.press.x);
        let dy = i64::from(point.y) - i64::from(self.press.y);
        let (rect, dx, first, second) = match self.grip {
            Grip::Master(divider) => {
                return Some(Edit::Split(shifted(divider.left, divider.space, dx)?));
            }
            Grip::Fork(cut) => {
                let next = cut.shifted(self.press, point);
                return Some(if cut.before == next.before {
                    Edit::Current
                } else {
                    Edit::Fork {
                        index: cut.index,
                        ratio: Ratio::new(next.before, cut.space)?,
                    }
                });
            }
            Grip::Strip(edge) => (
                self.mode.rect(self.slot.rect),
                self.mode.orient(dx, dy).0,
                edge,
                None,
            ),
            Grip::Float(first, second) => (self.slot.rect, dx, first, second),
        };
        let min = self.limits.min;
        let max = self.limits.max;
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

fn shifted(before: u32, space: u32, delta: i64) -> Option<Ratio> {
    let next = (i64::from(before) + delta).clamp(1, i64::from(space) - 1);
    Ratio::new(next as u32, space)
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
    /// stale geometry, expansion, and tiles with no adjustable edge.
    pub fn begin_resize(&self, output: Rect, slot: Slot, press: Point) -> Option<Resize> {
        self.resize_press(output, slot, press)?.grip()
    }

    pub(crate) fn resize_press(
        &self,
        output: Rect,
        slot: Slot,
        press: Point,
    ) -> Option<ResizePress> {
        let clip = slot.clip?;
        if !clip.contains(press) || !matches!(slot.layer, Layer::Tile | Layer::Float) {
            return None;
        }
        let edit = if self.mode == Mode::Split && slot.layer == Layer::Tile {
            Edit::Grip {
                window: slot.window,
                press,
                clip,
            }
        } else {
            Edit::Current
        };
        let current = self
            .project_edit(
                output,
                None,
                |_, p| p.visible.then_some(p.limits),
                |id| self.mapping(id),
                edit,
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
        let bounds;
        let grip = if slot.layer == Layer::Float {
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
                (true, true) if corner => Grip::Float(horizontal, Some(vertical)),
                (true, true) if dy < dx => Grip::Float(vertical, None),
                (true, _) => Grip::Float(horizontal, None),
                (_, true) => Grip::Float(vertical, None),
                _ => return None,
            }
        } else if !self.mode.is_strip() {
            bounds = current.view?;
            match current.cut {
                Some(cut) => Grip::Fork(cut),
                None => Grip::Master(current.divider?),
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
                return Some(ResizePress::Fixed {
                    clip: actual.clip?,
                    bounds,
                    limits,
                    minimum: min,
                });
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
            Grip::Strip(edge)
        };
        Some(ResizePress::Adjustable(Resize {
            output,
            slot,
            canonical_clip: actual.clip?,
            press,
            mode: self.mode,
            bounds,
            limits,
            grip,
        }))
    }

    pub(crate) fn still_pressed(&self, drag: Resize) -> bool {
        self.begin_resize(drag.output, drag.slot, drag.press) == Some(drag)
    }

    /// The divider belongs to an entire branch. Its pressed descendant can
    /// hit a maximum or lose its last pixel without losing the grab.
    pub(crate) fn resize_feedback(
        &self,
        drag: Resize,
        point: Point,
    ) -> Option<(Rect, [Option<Rect>; 2])> {
        let (edge, corner) = drag.edges();
        if let Grip::Fork(cut) = drag.grip {
            if !self.still_pressed(drag) {
                return None;
            }
            let side = cut.shifted(drag.press, point).side()?;
            return Some((side, [Slot::edge(side, edge, false), None]));
        }
        let slot = self.preview_resize(drag, point)?;
        Some((
            slot.rect,
            [slot.guide(edge), corner.and_then(|other| slot.guide(other))],
        ))
    }

    fn resized(&self, drag: Resize, point: Point) -> Option<(Slot, Edit)> {
        if self.mode != drag.mode
            || matches!(drag.grip, Grip::Master(d) if d.revision != self.partition_revision())
        {
            return None;
        }
        let mut edit = drag.edit(point)?;
        let projected = self
            .project_edit(
                drag.output,
                None,
                |_, p| p.visible.then_some(p.limits),
                |id| self.mapping(id),
                edit,
            )
            .ok()?;
        let slot = projected
            .plan
            .slots
            .into_iter()
            .find(|s| s.window == drag.slot.window && s.layer == drag.slot.layer)?;
        if !matches!(drag.grip, Grip::Fork(_)) {
            slot.clip?;
        }
        if let Grip::Master(_) = drag.grip {
            let divider = projected.divider?;
            edit = Edit::Split(Ratio::new(divider.left, divider.space)?);
        }
        Some((slot, edit))
    }

    /// Return the solver's constrained result, not unconstrained pointer
    /// geometry.
    pub fn preview_resize(&self, drag: Resize, point: Point) -> Option<Slot> {
        if matches!(drag.grip, Grip::Fork(_)) && !self.still_pressed(drag) {
            return None;
        }
        Some(self.resized(drag, point)?.0)
    }

    /// Apply only a still-current press. Reversal to the original dimensions
    /// preserves fractional presets, fit mode, float requests and split ratio.
    pub fn resize(&mut self, drag: Resize, point: Point) -> bool {
        if !self.still_pressed(drag) {
            return false;
        }
        let Some((slot, edit)) = self.resized(drag, point) else {
            return false;
        };
        match edit {
            // A constrained descendant may keep its size while its fork moves.
            Edit::Fork { index, ratio } => return self.split.set_ratio(index, ratio),
            _ if slot.rect == drag.slot.rect && slot.clip == Some(drag.canonical_clip) => {
                return true;
            }
            Edit::Column { window, width, x } => {
                self.set_width(window, Width::Logical(NonZeroU32::new(width).unwrap()));
                self.strip.anchor = Some((window, x));
                self.strip.pan = Some(0);
                self.strip.pinned = true;
            }
            Edit::Split(ratio) => self.change_master_split().ratio = Some(ratio),
            Edit::Float { window, offset } if self.summoned(window) => {
                self.scratchpad = Some((window, offset));
            }
            Edit::Float { window, offset } => {
                self.placement_mut(window).unwrap().floating = Some(offset)
            }
            Edit::Current | Edit::Grip { .. } | Edit::Masters { .. } => return false,
        }
        true
    }
}
