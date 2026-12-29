use super::{Direction, Layer, Layout, Mode, Target};
use crate::WindowId;

/// Accelerators for the same placement edits as dropping a tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnEdit {
    StackLeft,
    Unstack,
}

impl Layout {
    pub(crate) fn edit_column(
        &mut self,
        window: WindowId,
        edit: ColumnEdit,
        mut mapped: impl FnMut(WindowId) -> bool,
    ) -> bool {
        if self.mode != Mode::Scroll || self.layer(window) != Some(Layer::Tile) || !mapped(window) {
            return false;
        }
        let index = self.strip.column(window).expect("active tile");
        // An offscreen column can be brought into view, but a pending
        // configure, float or hidden row is never an insertion anchor.
        let eligible = |&id: &WindowId| id != window && self.tiled(id) && mapped(id);
        let (anchor, direction) = match edit {
            ColumnEdit::StackLeft => (
                self.strip.columns[..index]
                    .iter()
                    .rev()
                    .flat_map(|column| column.rows.iter().rev().copied())
                    .find(eligible),
                Direction::Down,
            ),
            ColumnEdit::Unstack => (
                self.strip.columns[index]
                    .rows
                    .iter()
                    .copied()
                    .find(eligible),
                Direction::Right,
            ),
        };
        let Some(anchor) = anchor else { return false };
        let target = Target {
            window: anchor,
            direction,
        };
        assert!(self.place(window, target), "distinct members of this strip");
        self.focus(window);
        let left = (edit == ColumnEdit::Unstack).then_some(anchor);
        self.strip.expose(window, left, 0);
        true
    }
}
