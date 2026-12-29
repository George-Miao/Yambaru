use super::{
    Edit, Grid, Layout, Limits, Ratio, Rect, Width, height_range, request_height, spans,
    width_range,
};
use crate::WindowId;

impl Layout {
    fn strip_limits(&self, id: WindowId) -> Option<Limits> {
        self.tiled(id)
            .then(|| self.mode.limits(self.tiles[&id].placement.limits))
    }

    fn strip_view(&self, output: Rect) -> Option<Rect> {
        let work = self.work(output)?;
        Some(
            self.mode
                .rect(self.viewport(work, |id| self.strip_limits(id)).ok()?),
        )
    }

    pub(super) fn strip_grid(&self, output: Rect) -> Option<(Grid, Rect)> {
        let view = self.strip_view(output)?;
        let mut grid = Grid::default();
        grid.strip(
            self,
            view.size.width(),
            None,
            |id| self.strip_limits(id),
            Edit::Current,
        )
        .ok()?;
        (!grid.bands.is_empty()).then_some((grid, view))
    }

    /// Pin a manual viewport, not a new centering policy. In particular a
    /// lone column can be centered even when automatic centering is off.
    pub(in crate::layout) fn center_columns(
        &mut self,
        window: WindowId,
        output: Rect,
        visible: bool,
    ) -> bool {
        let Some((grid, view)) = self.strip_grid(output) else {
            return false;
        };
        let band = grid.band(window).expect("tiled owner");
        let width = i64::from(view.size.width());
        let mut left = band.x;
        let mut right = left + i64::from(band.width);
        if visible {
            let start = self.strip.offset;
            let end = start + width;
            if left < start || right > end {
                return false;
            }
            for other in &grid.bands {
                let edge = other.x + i64::from(other.width);
                if other.x >= start && edge <= end {
                    left = left.min(other.x);
                    right = right.max(edge);
                }
            }
        }
        // Do not center a wide sibling's minimum past the active client's
        // last pixel. All rows share the band's leading edge.
        let slack = width - (right - left);
        let cap = self.strip_limits(window).unwrap().max.width();
        let offset = (left - slack.div_euclid(2)).min(band.x + (i64::from(cap) - width).max(0));
        self.strip.focus(window);
        self.strip.anchor = Some((window, band.x - offset));
        self.strip.pan = Some(0);
        self.strip.pinned = true;
        self.strip.reveal = None;
        true
    }

    pub(in crate::layout) fn step_width(
        &mut self,
        index: usize,
        window: WindowId,
        output: Rect,
        grow: bool,
    ) -> bool {
        let Some(view) = self.strip_view(output) else {
            return false;
        };
        let width = view.size.width();
        let column = &self.strip.columns[index];
        let (min, max) = width_range(column.rows.iter().filter_map(|&id| self.strip_limits(id)));
        let current = column.preset.resolve(width).clamp(min, max);
        if min >= width || (grow && current >= max.min(width)) || (!grow && current == min) {
            return false;
        }
        let requested = match column.preset.width {
            Width::Fraction(ratio) if !column.preset.fit => Some(ratio),
            _ => None,
        };
        if let Some(ratio) = step(requested, current, width, grow, min, max.min(width)) {
            self.resize_column(index, window, Width::Fraction(ratio));
        } else {
            self.fit_column(index, window);
        }
        true
    }

    /// Start with the row's actual share, not a presumed half. An automatic
    /// row may share space with any number of siblings or a fixed request.
    pub(in crate::layout) fn step_height(
        &self,
        index: usize,
        window: WindowId,
        output: Rect,
        grow: bool,
    ) -> Option<Ratio> {
        let height = self.strip_view(output)?.size.height();
        let column = &self.strip.columns[index];
        let mut grid = Grid::default();
        let group = grid.extend(&column.rows, |id| self.strip_limits(id));
        let rows = &mut grid.rows[group];
        let range = height_range(rows, window, height, self.gaps.inner)?;
        if range.min == range.max {
            return None;
        }
        if let Some((id, ratio)) = column.height {
            request_height(rows, id, ratio, height, self.gaps.inner);
        }
        let (_, mut cells) = spans(
            rows.len(),
            height,
            self.gaps.inner,
            |i| (rows[i].limits.min.height(), rows[i].limits.max.height()),
            |i| i == range.row,
        );
        let current = cells.nth(range.row)?;
        if (grow && current == range.max) || (!grow && current == range.min) {
            return None;
        }
        let requested = column
            .height
            .filter(|&(id, _)| id == window)
            .map(|(_, ratio)| ratio);
        step(requested, current, range.budget, grow, range.min, range.max)
    }
}

/// Keep exact tenths across odd output sizes. Start from the solved extent
/// instead if a client bound overrode the request. Only a column can fit
/// the entire budget, represented by None rather than an improper ratio.
fn step(
    requested: Option<Ratio>,
    current: u32,
    budget: u32,
    grow: bool,
    min: u32,
    max: u32,
) -> Option<Ratio> {
    let (n, d) = requested
        .filter(|ratio| ratio.of(budget) == current)
        .map_or((current, budget), |ratio| {
            (ratio.numerator, ratio.denominator)
        });
    let scale = if d.is_multiple_of(10) || d > u32::MAX / 10 {
        1
    } else {
        10
    };
    let denominator = d * scale;
    let tenth = denominator / 10;
    let numerator = if grow {
        (n * scale).saturating_add(tenth).min(denominator)
    } else {
        (n * scale).saturating_sub(tenth)
    };
    let Some(next) = Ratio::new(numerator, denominator) else {
        return Ratio::new(if grow { max } else { min }, budget);
    };
    let units = next.of(budget);
    if units == current {
        // A tenth of a tiny work area can be less than one logical unit.
        return Ratio::new(if grow { current + 1 } else { current - 1 }, budget);
    }
    if (min..=max).contains(&units) {
        Some(next)
    } else {
        Ratio::new(units.clamp(min, max), budget)
    }
}
