use super::{Column, Direction, Layer, Layout, Preset, Ratio, Rect, Target, Width};
use crate::WindowId;

/// Keyboard edits to an ordinary tile in the scrolling layout. Geometry
/// requests use the controlling output, before reservations and gaps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnEdit {
    MoveLeft,
    MoveRight,
    MoveFirst,
    MoveLast,
    MoveUp,
    MoveDown,
    StackLeft,
    Unstack,
    ConsumeOrExpelLeft,
    ConsumeOrExpelRight,
    ToggleTabs,
    Center(Rect),
    CenterVisible(Rect),
    CycleWidth,
    ToggleFit,
    DecreaseWidth(Rect),
    IncreaseWidth(Rect),
    CycleHeight,
    ResetHeight,
    DecreaseHeight(Rect),
    IncreaseHeight(Rect),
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

impl Column {
    fn active(&self, mut live: impl FnMut(WindowId) -> bool) -> Option<WindowId> {
        if live(self.selected) {
            Some(self.selected)
        } else {
            self.rows.iter().copied().find(|&id| live(id))
        }
    }
}

impl Layout {
    fn tile_column(&self, window: WindowId) -> Option<usize> {
        if !self.mode.is_strip() || self.layer(window) != Some(Layer::Tile) {
            return None;
        }
        self.strip.column(window)
    }

    /// The active strip's stored row order for an ordinary tiled member.
    /// Includes inactive tabs and temporarily suppressed or floated siblings.
    pub fn column_members(&self, id: WindowId) -> Option<&[WindowId]> {
        Some(&self.strip.columns[self.tile_column(id)?].rows)
    }

    /// Return to the last focused row, or the same live fallback as a tab
    /// stack. A column need not have any pixels in the current viewport.
    pub(crate) fn column_end(
        &self,
        window: WindowId,
        last: bool,
        mut mapped: impl FnMut(WindowId) -> bool,
    ) -> Option<WindowId> {
        let index = self.tile_column(window)?;
        if !mapped(window) {
            return None;
        }
        let mut columns = self
            .strip
            .columns
            .iter()
            .enumerate()
            .filter_map(|(i, c)| Some((i, c.active(|id| self.tiled(id) && mapped(id))?)));
        let (end, id) = if last {
            columns.next_back()?
        } else {
            columns.next()?
        };
        (end != index).then_some(id)
    }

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
        let Some(index) = self.tile_column(window) else {
            return false;
        };
        if !mapped(window) {
            return false;
        }
        let column = &self.strip.columns[index];
        // Provisional clients occupy space but cannot anchor an edit.
        let mut eligible = |&id: &WindowId| id != window && self.tiled(id) && mapped(id);
        match edit {
            ColumnEdit::MoveLeft
            | ColumnEdit::MoveRight
            | ColumnEdit::MoveFirst
            | ColumnEdit::MoveLast => {
                let live = |c: &Column| c.rows.iter().any(&mut eligible);
                let (before, after) = self.strip.columns.split_at(index);
                let next = match edit {
                    ColumnEdit::MoveLeft => before.iter().rposition(live),
                    ColumnEdit::MoveFirst => before.iter().position(live),
                    ColumnEdit::MoveRight => {
                        after[1..].iter().position(live).map(|i| index + 1 + i)
                    }
                    ColumnEdit::MoveLast => {
                        after[1..].iter().rposition(live).map(|i| index + 1 + i)
                    }
                    _ => unreachable!(),
                };
                let Some(next) = next else { return false };
                let columns = &mut self.strip.columns;
                match edit {
                    ColumnEdit::MoveFirst => columns[next..=index].rotate_right(1),
                    ColumnEdit::MoveLast => columns[index..=next].rotate_left(1),
                    _ => columns.swap(index, next),
                }
                self.focus(window);
                return true;
            }
            ColumnEdit::MoveUp | ColumnEdit::MoveDown => {
                let row = column.rows.iter().position(|&id| id == window).unwrap();
                let next = if edit == ColumnEdit::MoveUp {
                    column.rows[..row].iter().rposition(eligible)
                } else {
                    column.rows[row + 1..]
                        .iter()
                        .position(eligible)
                        .map(|i| row + 1 + i)
                };
                let Some(next) = next else { return false };
                self.strip.columns[index].rows.swap(row, next);
                self.strip.columns[index].selected = window;
            }
            ColumnEdit::StackLeft
            | ColumnEdit::Unstack
            | ColumnEdit::ConsumeOrExpelLeft
            | ColumnEdit::ConsumeOrExpelRight => {
                let right = matches!(edit, ColumnEdit::ConsumeOrExpelRight | ColumnEdit::Unstack);
                let sibling = if edit == ColumnEdit::StackLeft {
                    None
                } else {
                    column.rows.iter().copied().find(&mut eligible)
                };
                let (anchor, direction) = if let Some(other) = sibling {
                    (
                        other,
                        if right {
                            Direction::Right
                        } else {
                            Direction::Left
                        },
                    )
                } else {
                    if edit == ColumnEdit::Unstack {
                        return false;
                    }
                    let bottom = |c: &Column| c.rows.iter().rev().copied().find(&mut eligible);
                    let neighbor = if right {
                        self.strip.columns[index + 1..].iter().find_map(bottom)
                    } else {
                        self.strip.columns[..index].iter().rev().find_map(bottom)
                    };
                    let Some(other) = neighbor else { return false };
                    (other, Direction::Down)
                };
                let target = Target {
                    window: anchor,
                    direction: self.mode.direction(direction),
                };
                assert!(self.place(window, target));
                self.focus(window);
                self.strip.expose(window, sibling, 0);
                return true;
            }
            ColumnEdit::ToggleTabs => {
                if !column.tabbed && !column.rows.iter().any(eligible) {
                    return false;
                }
                let column = &mut self.strip.columns[index];
                column.tabbed = !column.tabbed;
                column.selected = window;
            }
            ColumnEdit::Center(output) | ColumnEdit::CenterVisible(output) => {
                return self.center_columns(
                    window,
                    output,
                    matches!(edit, ColumnEdit::CenterVisible(_)),
                );
            }
            ColumnEdit::CycleWidth => {
                let next = match column.preset.width {
                    Width::Fraction(ratio) => ratio.next_preset(),
                    Width::Logical(_) => Ratio::default(),
                };
                self.resize_column(index, window, Width::Fraction(next));
            }
            ColumnEdit::ToggleFit => self.fit_column(index, window),
            ColumnEdit::DecreaseWidth(output) | ColumnEdit::IncreaseWidth(output) => {
                let grow = matches!(edit, ColumnEdit::IncreaseWidth(_));
                if !self.step_width(index, window, output, grow) {
                    return false;
                }
            }
            ColumnEdit::CycleHeight
            | ColumnEdit::DecreaseHeight(_)
            | ColumnEdit::IncreaseHeight(_) => {
                if column.tabbed || !column.rows.iter().any(eligible) {
                    return false;
                }
                let ratio = match edit {
                    ColumnEdit::CycleHeight => column
                        .height
                        .filter(|&(id, _)| id == window)
                        .map(|(_, ratio)| ratio)
                        .unwrap_or_default()
                        .next_preset(),
                    ColumnEdit::DecreaseHeight(output) | ColumnEdit::IncreaseHeight(output) => {
                        let grow = matches!(edit, ColumnEdit::IncreaseHeight(_));
                        let Some(next) = self.step_height(index, window, output, grow) else {
                            return false;
                        };
                        next
                    }
                    _ => unreachable!(),
                };
                self.strip.columns[index].height = Some((window, ratio));
            }
            ColumnEdit::ResetHeight => {
                if column.tabbed || self.strip.columns[index].height.take().is_none() {
                    return false;
                }
            }
        }
        // A size change is not a pan. Keep automatic centering active,
        // and only nudge a manual viewport if the width changed.
        self.strip.focus(window);
        if self.strip.pan.is_some()
            && matches!(
                edit,
                ColumnEdit::CycleWidth
                    | ColumnEdit::ToggleFit
                    | ColumnEdit::DecreaseWidth(_)
                    | ColumnEdit::IncreaseWidth(_)
            )
        {
            self.strip.expose(window, None, 0);
        }
        true
    }
}
