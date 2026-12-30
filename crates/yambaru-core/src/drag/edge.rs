use super::evidence::Space;
use super::{Drag, Hit, Sample, Tile};
use crate::WorkspaceId;
use crate::control::Target;
use crate::geometry::Rect;
use crate::layout::{Direction, Layer, ResizePress};
use crate::scene::{Output, Scene};

/// A physical edge of one accepted strip tile. Two presses may have
/// different grab serials and pointer coordinates, but not different
/// placements, presentations or axes. The seat pairs devices and times.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResizeEdge {
    tile: Tile,
    home: Option<WorkspaceId>,
    space: Space,
    head: Output,
    work: Rect,
    side: Direction,
    grouping: u64,
    adjustable: bool,
}

impl ResizeEdge {
    /// Recheck the frontmost hit after a flip, including while no button
    /// is held. Returning to the same edge later cannot revive a lost hit.
    pub fn displayed(&self, sample: Sample<'_>) -> bool {
        sample.head.active == self.space
            && sample.head.head == self.head
            && sample.head.work == self.work
            && sample.hit == Hit::Window(&self.tile)
    }
}

impl Tile {
    // A cropped body or a letterbox inset must not move the hot zone.
    // Compare exact half-open boundaries; ties prefer left, right, top, bottom.
    pub(super) fn nearest(&self, x: f64, y: f64) -> Option<Direction> {
        let rect = self.slot.rect;
        let left = f64::from(rect.origin.x);
        let top = f64::from(rect.origin.y);
        let right = rect.right() as f64;
        let bottom = rect.bottom() as f64;
        let [l, t, r, b] = self.fit.clip();
        [
            (l == left, x - left, Direction::Left),
            (r == right, right - x, Direction::Right),
            (t == top, y - top, Direction::Up),
            (b == bottom, bottom - y, Direction::Down),
        ]
        .into_iter()
        .filter(|&(visible, distance, _)| visible && distance <= 12.)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(_, _, side)| side)
    }
}

impl Drag {
    /// Identify the pressed edge, or revalidate it at a later sample of
    /// this resize. A different hit or a different nearest edge cannot arm it.
    pub fn resize_edge(&self, scene: &Scene, sample: Sample<'_>) -> Option<ResizeEdge> {
        let press = self.resize?;
        let tile = self.source?;
        let space = self.origin.active;
        if !space.mode.is_strip()
            || tile.slot.layer != Layer::Tile
            || sample.head != &self.origin
            || sample.hit != Hit::Window(&tile)
        {
            return None;
        }
        let point = self.validate(scene, sample)?;
        let side = tile.nearest(self.press.0, self.press.1)?;
        if !tile.covers(sample, point) || tile.nearest(sample.x, sample.y) != Some(side) {
            return None;
        }
        let view = scene.control().view(tile.target)?;
        if tile.canonical_clip != Some(view.clip)
            || press.clip() != view.clip
            || tile.slot.rect != view.slot
            || tile.slot.tab_position() != view.tab
            || view.scale != self.origin.head.scale
            || view.color != self.origin.head.color
            || !self.press_current(scene, press)
        {
            return None;
        }
        Some(ResizeEdge {
            tile,
            home: self.home,
            space,
            head: self.origin.head,
            work: self.origin.work,
            side,
            grouping: scene
                .layout(space.id)?
                .grouping(tile.target.placement.window)?,
            adjustable: matches!(press, ResizePress::Adjustable(_)),
        })
    }

    /// Verify the release and queue a sizing request, leaving the grab to
    /// the seat. The next solve accepts it only if the current keyboard
    /// owner can stay visible. A stale edge never falls back to a drag.
    pub fn finish_edge(
        self,
        scene: &mut Scene,
        sample: Sample<'_>,
        edge: ResizeEdge,
        keyboard: Option<Target>,
    ) -> bool {
        self.resize_edge(scene, sample) == Some(edge)
            && scene.request_edge(edge.tile.target, edge.side, edge.grouping, keyboard)
    }
}
