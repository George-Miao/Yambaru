use super::{Direction, Layer, Layout, Preset, Ratio, Target, Width};
use crate::WindowId;

/// Keyboard edits to an ordinary tile in the scrolling layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnEdit {
    StackLeft,
    Unstack,
    ToggleTabs,
    CycleWidth,
    ToggleFit,
    CycleHeight,
    ResetHeight,
}

impl Ratio {
    pub(super) fn next_preset(self) -> Self {
        // A pointer-sized divider can encode the same share at any extent.
        let n = u64::from(self.numerator);
        let d = u64::from(self.denominator);
        if n * 2 == d {
            Self::new(2, 3).unwrap()
        } else if n * 3 == d * 2 {
            Self::new(1, 3).unwrap()
        } else {
            Self::default()
        }
    }
}

impl Layout {
    pub(super) fn resize_column(&mut self, index: usize, window: WindowId, width: Width) {
        let preset = Preset { width, fit: false };
        self.strip.columns[index].preset = preset;
        self.tiles.get_mut(&window).unwrap().presets[self.mode.strip_index()] = preset;
    }

    pub(super) fn fit_column(&mut self, index: usize, window: WindowId) {
        let column = &mut self.strip.columns[index];
        column.preset.fit = !column.preset.fit;
        if column.rows.len() == 1 {
            self.tiles.get_mut(&window).unwrap().presets[self.mode.strip_index()] = column.preset;
        }
    }

    pub(crate) fn edit_column(
        &mut self,
        window: WindowId,
        edit: ColumnEdit,
        mut mapped: impl FnMut(WindowId) -> bool,
    ) -> bool {
        if !self.mode.is_strip() || self.layer(window) != Some(Layer::Tile) || !mapped(window) {
            return false;
        }
        let index = self.strip.column(window).expect("active tile");
        // An offscreen column can be brought into view, but a pending
        // configure, float or hidden row is never an insertion anchor.
        let column = &self.strip.columns[index];
        let eligible = |&id: &WindowId| id != window && self.tiled(id) && mapped(id);
        match edit {
            ColumnEdit::StackLeft | ColumnEdit::Unstack => {
                let (anchor, direction) = if edit == ColumnEdit::StackLeft {
                    let previous = self.strip.columns[..index]
                        .iter()
                        .rev()
                        .flat_map(|c| c.rows.iter().rev().copied())
                        .find(eligible);
                    (previous, Direction::Down)
                } else {
                    (column.rows.iter().copied().find(eligible), Direction::Right)
                };
                let Some(anchor) = anchor else { return false };
                let target = Target {
                    window: anchor,
                    direction: self.mode.direction(direction),
                };
                assert!(self.place(window, target));
                self.focus(window);
                let left = (edit == ColumnEdit::Unstack).then_some(anchor);
                self.strip.expose(window, left, 0);
                return true;
            }
            ColumnEdit::ToggleTabs => {
                let selected = if column.tab.is_some() {
                    None
                } else if column.rows.iter().any(eligible) {
                    Some(window)
                } else {
                    return false;
                };
                self.strip.columns[index].tab = selected;
            }
            ColumnEdit::CycleWidth => {
                let next = match column.preset.width {
                    Width::Fraction(ratio) => ratio.next_preset(),
                    Width::Logical(_) => Ratio::default(),
                };
                self.resize_column(index, window, Width::Fraction(next));
            }
            ColumnEdit::ToggleFit => self.fit_column(index, window),
            ColumnEdit::CycleHeight => {
                if column.tab.is_some() || !column.rows.iter().any(eligible) {
                    return false;
                }
                let current = column
                    .height
                    .filter(|&(id, _)| id == window)
                    .map(|(_, ratio)| ratio)
                    .unwrap_or_default();
                self.strip.columns[index].height = Some((window, current.next_preset()));
            }
            ColumnEdit::ResetHeight => {
                if column.tab.is_some() || self.strip.columns[index].height.take().is_none() {
                    return false;
                }
            }
        }
        // A size change is not a pan. Keep automatic centering active,
        // and only nudge a manual viewport if the width changed.
        self.strip.focus(window);
        if self.strip.pan.is_some()
            && matches!(edit, ColumnEdit::CycleWidth | ColumnEdit::ToggleFit)
        {
            self.strip.expose(window, None, 0);
        }
        true
    }
}
