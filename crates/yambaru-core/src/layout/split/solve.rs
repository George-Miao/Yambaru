use super::{Axis, Node, Tree};
use crate::WindowId;
use crate::geometry::{Point, Rect, Size};
use crate::layout::resize::Edit;
use crate::layout::solve::Partition;
use crate::layout::{CoordinateOverflow, Direction, Layer, Limits, Ratio, Slot};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::layout) struct Cut {
    pub index: usize,
    pub edge: Direction,
    pub before: u32,
    pub space: u32,
    revision: u64,
    bounds: Rect,
    range: (u32, u32),
}

/// An absent subtree contributes neither size nor gap. A visible subtree can
/// still get no cell when several clients compete for a single logical unit.
#[derive(Clone, Copy)]
struct Region {
    start: usize,
    limits: Option<Limits>,
    focused: bool,
    cell: Option<Rect>,
}

impl Axis {
    fn length(self, size: Size) -> u32 {
        match self {
            Self::X => size.width(),
            Self::Y => size.height(),
        }
    }

    fn dimensions(self, along: u32, across: u32) -> Size {
        match self {
            Self::X => Size::new(along, across),
            Self::Y => Size::new(across, along),
        }
        .unwrap()
    }

    fn merge(self, a: Size, b: Size, gap: u32) -> Size {
        let total = (self.length(a) + self.length(b)).saturating_add(gap);
        let across = self.other();
        self.dimensions(
            total.min(i32::MAX as u32),
            across.length(a).max(across.length(b)),
        )
    }

    fn slice(
        self,
        cell: Rect,
        start: u32,
        length: u32,
    ) -> Result<Option<Rect>, CoordinateOverflow> {
        if length == 0 {
            return Ok(None);
        }
        let mut origin = cell.origin;
        let coordinate = match self {
            Self::X => &mut origin.x,
            Self::Y => &mut origin.y,
        };
        *coordinate = coordinate
            .checked_add(start as i32)
            .ok_or(CoordinateOverflow)?;
        Ok(Some(Rect {
            origin,
            size: self.dimensions(length, self.other().length(cell.size)),
        }))
    }

    fn edge(self, trailing: bool) -> Direction {
        match (self, trailing) {
            (Self::X, false) => Direction::Right,
            (Self::X, true) => Direction::Left,
            (Self::Y, false) => Direction::Down,
            (Self::Y, true) => Direction::Up,
        }
    }

    fn partition(
        self,
        cell: Rect,
        a: Region,
        b: Region,
        gap: u32,
        ratio: Ratio,
    ) -> Option<Partition> {
        let span = |l: Limits| (self.length(l.min), self.length(l.max));
        Some(Partition::new(
            self.length(cell.size),
            gap,
            span(a.limits?),
            span(b.limits?),
            ratio,
            b.focused,
        ))
    }
}

impl Tree {
    // Subtree lengths make both child lookups constant time. Measure in
    // postorder, then allocate in reverse order using the same scratch space.
    fn measure(&self, gap: u32, tiled: impl Fn(WindowId) -> Option<Limits>) -> Vec<Region> {
        let mut regions: Vec<Region> = Vec::with_capacity(self.nodes.len());
        for (index, node) in self.nodes.iter().enumerate() {
            let (start, limits, focused) = match *node {
                Node::Leaf(id) => {
                    let limits = tiled(id);
                    (index, limits, limits.is_some() && self.focus == Some(id))
                }
                Node::Fork(axis, _) => {
                    let b = regions[index - 1];
                    let a = regions[b.start - 1];
                    let limits = match (a.limits, b.limits) {
                        (Some(left), Some(right)) => Some(Limits {
                            // Gaps can shrink to zero before clipping a client.
                            min: axis.merge(left.min, right.min, 0),
                            max: axis.merge(left.max, right.max, gap),
                        }),
                        (Some(l), None) | (None, Some(l)) => Some(l),
                        (None, None) => None,
                    };
                    (a.start, limits, a.focused || b.focused)
                }
            };
            regions.push(Region {
                start,
                limits,
                focused,
                cell: None,
            });
        }
        regions
    }

    pub(in crate::layout) fn project(
        &self,
        slots: &mut Vec<Slot>,
        view: Rect,
        gap: u32,
        tiled: impl Fn(WindowId) -> Option<Limits>,
        edit: Edit,
    ) -> Result<Option<Cut>, CoordinateOverflow> {
        let mut regions = self.measure(gap, tiled);
        let Some(root) = regions.last_mut().filter(|root| root.limits.is_some()) else {
            return Ok(None);
        };
        root.cell = Some(view);
        for (index, node) in self.nodes.iter().enumerate().rev() {
            let Node::Fork(axis, stored) = *node else {
                continue;
            };
            let Some(cell) = regions[index].cell else {
                continue;
            };
            let b = index - 1;
            let a = regions[b].start - 1;
            let ratio = match edit {
                Edit::Fork { index: i, ratio } if i == index => ratio,
                _ => stored,
            };
            let Some(parts) = axis.partition(cell, regions[a], regions[b], gap, ratio) else {
                let only = if regions[a].limits.is_some() { a } else { b };
                regions[only].cell = Some(cell);
                continue;
            };
            regions[a].cell = axis.slice(cell, 0, parts.before)?;
            regions[b].cell =
                axis.slice(cell, parts.before + parts.gap, parts.space - parts.before)?;
        }
        for (node, region) in self.nodes.iter().zip(&regions) {
            let (Node::Leaf(window), Some(limits)) = (*node, region.limits) else {
                continue;
            };
            let rect = region.cell.map_or_else(
                || Rect {
                    origin: view.origin,
                    size: limits.min,
                },
                |cell| Rect {
                    origin: cell.origin,
                    size: limits.constrain(cell.size.width(), cell.size.height()),
                },
            );
            slots.push(Slot {
                window,
                layer: Layer::Tile,
                tab: None,
                rect,
                clip: region.cell.and_then(|cell| rect.intersection(cell)),
            });
        }
        Ok(match edit {
            Edit::Grip {
                window,
                press,
                clip,
            } => self.grip(&regions, window, press, clip, gap),
            _ => None,
        })
    }

    fn grip(
        &self,
        regions: &[Region],
        window: WindowId,
        press: Point,
        tile: Rect,
        gap: u32,
    ) -> Option<Cut> {
        let mut child = self.index(window)?;
        let mut best = None;
        while let Some(index) = self.parent(child) {
            let trailing = child + 1 == index;
            let side = regions[child].cell?;
            child = index;
            let Node::Fork(axis, ratio) = self.nodes[index] else {
                unreachable!()
            };
            let bounds = regions[index].cell?;
            let b = regions[index - 1];
            let a = regions[b.start - 1];
            let Some(parts) = axis.partition(bounds, a, b, gap, ratio) else {
                continue;
            };
            if parts.range.0 >= parts.range.1 {
                continue;
            }
            // A capped or cropped client need not reach its cell's edge.
            // Nor can it grab through a neighboring branch.
            let edge = axis.edge(trailing);
            let distance = match edge {
                Direction::Left if side.origin.x == tile.origin.x => {
                    press.x.abs_diff(tile.origin.x) as u64
                }
                Direction::Up if side.origin.y == tile.origin.y => {
                    press.y.abs_diff(tile.origin.y) as u64
                }
                Direction::Right if side.right() == tile.right() => {
                    (tile.right() - 1).abs_diff(press.x.into())
                }
                Direction::Down if side.bottom() == tile.bottom() => {
                    (tile.bottom() - 1).abs_diff(press.y.into())
                }
                _ => continue,
            };
            if best.is_none_or(|(old, _)| distance < old) {
                best = Some((distance, Cut::new(self, index, edge, bounds, parts)));
            }
        }
        best.map(|(_, cut)| cut)
    }
}

impl Cut {
    pub(in crate::layout) fn shifted(mut self, press: Point, point: Point) -> Self {
        let (from, to) = match self.edge {
            Direction::Left | Direction::Right => (press.x, point.x),
            Direction::Up | Direction::Down => (press.y, point.y),
        };
        let before = i64::from(self.before) + i64::from(to) - i64::from(from);
        self.before = before.clamp(self.range.0.into(), self.range.1.into()) as u32;
        self
    }

    pub(in crate::layout) fn side(self) -> Option<Rect> {
        let axis = match self.edge {
            Direction::Left | Direction::Right => Axis::X,
            Direction::Up | Direction::Down => Axis::Y,
        };
        let (start, length) = if matches!(self.edge, Direction::Left | Direction::Up) {
            let length = self.space - self.before;
            (axis.length(self.bounds.size) - length, length)
        } else {
            (0, self.before)
        };
        axis.slice(self.bounds, start, length).ok()?
    }

    fn new(tree: &Tree, index: usize, edge: Direction, bounds: Rect, parts: Partition) -> Self {
        Self {
            index,
            edge,
            bounds,
            revision: tree.revision,
            before: parts.before,
            space: parts.space,
            range: parts.range,
        }
    }
}
