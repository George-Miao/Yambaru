use std::num::NonZeroUsize;

use super::resize::Edit;
use super::{Layer, Layout, Mapping, MasterSplit, Mode, Order};
use crate::WindowId;
use crate::geometry::Rect;

/// Change only the active master-stack or deck partition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MasterEdit {
    IncreaseCount,
    DecreaseCount,
    CycleWidth,
}

impl Layout {
    pub(super) fn master_layout(&self) -> (&Order, &MasterSplit) {
        match self.mode {
            Mode::Master => (&self.master, &self.master_split),
            Mode::Deck => (&self.deck.order, &self.deck.split),
            _ => unreachable!("not a master layout"),
        }
    }

    // A receipt belongs to this partition even when constraints make the
    // old and new dividers land on identical coordinates.
    pub(super) fn change_master_split(&mut self) -> &mut MasterSplit {
        let split = match self.mode {
            Mode::Master => &mut self.master_split,
            Mode::Deck => &mut self.deck.split,
            _ => unreachable!("not a master layout"),
        };
        split.revision += 1;
        split
    }

    pub(crate) fn edit_master(
        &mut self,
        window: WindowId,
        edit: MasterEdit,
        output: Rect,
        mut mapped: impl FnMut(WindowId) -> bool,
    ) -> bool {
        if !matches!(self.mode, Mode::Master | Mode::Deck)
            || self.layer(window) != Some(Layer::Tile)
            || !mapped(window)
        {
            return false;
        }
        let (order, split) = self.master_layout();
        let mut tiles = order.windows.iter().copied().filter(|&id| self.tiled(id));
        // A provisional row occupies space but cannot be the one crossing
        // the boundary. Count actual slots so closing a master can never
        // leave a series of invisible decrements behind.
        let mut rows = 0;
        let mut last = None;
        for id in tiles
            .by_ref()
            .take(split.count.unwrap_or(self.masters).get())
        {
            rows += 1;
            last = Some(id);
        }
        let mut ratio = split.ratio.unwrap_or(self.ratio);
        let count = match edit {
            MasterEdit::IncreaseCount => {
                if !tiles.next().is_some_and(&mut mapped) || tiles.next().is_none() {
                    return false;
                }
                rows + 1
            }
            MasterEdit::DecreaseCount => {
                if rows < 2 || !last.is_some_and(&mut mapped) {
                    return false;
                }
                rows - 1
            }
            MasterEdit::CycleWidth => {
                if tiles.next().is_none() {
                    return false;
                }
                ratio = ratio.next_preset();
                rows
            }
        };
        // A buffer can occupy a slot yet show only letterbox bars after a
        // count or width change. Dry-run the same layout, including tab
        // selection, and publish nothing unless both sides and the owner fit.
        let mut mapping = |id| {
            if id == window || mapped(id) {
                self.mapping(id)
            } else {
                Mapping::Surface(None)
            }
        };
        let Ok(next) = self.project_edit(
            output,
            None,
            |_, p| p.visible.then_some(p.limits),
            &mut mapping,
            Edit::Masters {
                window,
                count,
                ratio,
            },
        ) else {
            return false;
        };
        if next.divider.is_none() {
            return false;
        }
        let mut master = false;
        let mut stack = false;
        let mut owner = false;
        for (i, slot) in next
            .plan
            .slots
            .iter()
            .filter(|s| s.layer == Layer::Tile)
            .enumerate()
        {
            if slot
                .clip
                .is_some_and(|clip| mapping(slot.window).fits(slot.rect, clip))
            {
                owner |= slot.window == window;
                // Promotion cannot turn a lone provisional master into
                // permission to restructure the remaining live stack.
                master |= i < count.min(rows);
                stack |= i >= count;
            } else if edit == MasterEdit::IncreaseCount && i + 1 == count {
                return false;
            }
        }
        if !owner || !master || !stack {
            return false;
        }
        let split = self.change_master_split();
        match edit {
            MasterEdit::CycleWidth => split.ratio = Some(ratio),
            MasterEdit::IncreaseCount | MasterEdit::DecreaseCount => {
                split.count = NonZeroUsize::new(count)
            }
        }
        // Classify the owner against the new boundary. Demotion selects a
        // tab; promotion leaves the preference for the solver to substitute.
        self.focus(window)
    }
}
