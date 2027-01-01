mod columns;

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;

use super::resize::{Divider, Edit};
use super::split::Cut;
use super::{
    Center, Expansion, Insets, Layer, Layout, Limits, Mapping, MasterSplit, Mode, Order, Plan,
    Preset, Ratio, Reveal, Slot, Tab, Width,
};
use crate::WindowId;
use crate::geometry::{Point, Rect, Size};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoordinateOverflow;

impl fmt::Display for CoordinateOverflow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("layout origin exceeds the signed logical coordinate range")
    }
}

impl std::error::Error for CoordinateOverflow {}

fn point(x: i64, y: i64) -> Result<Point, CoordinateOverflow> {
    Ok(Point {
        x: x.try_into().map_err(|_| CoordinateOverflow)?,
        y: y.try_into().map_err(|_| CoordinateOverflow)?,
    })
}

impl Insets {
    pub(super) fn apply(self, rect: Rect) -> Result<Option<Rect>, CoordinateOverflow> {
        let width = rect
            .size
            .width()
            .saturating_sub(self.left.saturating_add(self.right));
        let height = rect
            .size
            .height()
            .saturating_sub(self.top.saturating_add(self.bottom));
        let Some(size) = Size::new(width, height) else {
            return Ok(None);
        };
        let origin = point(
            i64::from(rect.origin.x) + i64::from(self.left),
            i64::from(rect.origin.y) + i64::from(self.top),
        )?;
        Ok(Some(Rect { origin, size }))
    }
}

impl Limits {
    pub(super) fn constrain(self, width: u32, height: u32) -> Size {
        let width = width.clamp(self.min.width(), self.max.width());
        let height = height.clamp(self.min.height(), self.max.height());
        Size::new(width, height).expect("limits are positive surface sizes")
    }
}

impl Preset {
    fn resolve(self, available: u32) -> u32 {
        if self.fit {
            return available;
        }
        match self.width {
            Width::Logical(width) => width.get().min(available),
            Width::Fraction(ratio) => ratio.of(available).max(1),
        }
    }
}

struct Row {
    id: WindowId,
    limits: Limits,
}

struct Band {
    rows: Range<usize>,
    x: i64,
    width: u32,
    tab: Option<WindowId>,
}

/// A projected column references just its visible tiled rows. Neither filtering
/// nor a master count change edits the persistent groups.
#[derive(Default)]
struct Grid {
    rows: Vec<Row>,
    bands: Vec<Band>,
}

struct Scroll {
    offset: i64,
    anchor: WindowId,
    travel: Option<Travel>,
}

// Relative to the projected slots, not to the last sampled frame.
pub(crate) struct Travel {
    pub(crate) base: i64,
    pub(crate) start: i64,
    pub(crate) end: i64,
}

/// A finite split with optional padding. The leading size and the grip
/// bounds are derived from the same pair of client or subtree limits.
pub(super) struct Partition {
    pub before: u32,
    pub gap: u32,
    pub space: u32,
    pub range: (u32, u32),
}

impl Partition {
    pub(super) fn new(
        extent: u32,
        inner: u32,
        (min_a, max_a): (u32, u32),
        (min_b, max_b): (u32, u32),
        ratio: Ratio,
        trailing_focus: bool,
    ) -> Self {
        let gap = inner.min(extent.saturating_sub(min_a + min_b));
        let space = extent - gap;
        let range = if space < 2 {
            let chosen = u32::from(!trailing_focus);
            (chosen, chosen)
        } else {
            // When both minima cannot fit, clip clients but never waste
            // scarce space beyond one child's maximum.
            let (a, b) = if min_a + min_b > space {
                (1, 1)
            } else {
                (min_a, min_b)
            };
            let lower = a.max(space.saturating_sub(max_b));
            let upper = max_a.min(space - b);
            (lower.min(upper), upper)
        };
        Self {
            before: ratio.of(space).clamp(range.0, range.1),
            gap,
            space,
            range,
        }
    }
}

impl Grid {
    fn extend(
        &mut self,
        order: &[WindowId],
        tiled: impl Fn(WindowId) -> Option<Limits>,
    ) -> Range<usize> {
        let start = self.rows.len();
        self.rows.extend(order.iter().filter_map(|&id| {
            Some(Row {
                id,
                limits: tiled(id)?,
            })
        }));
        start..self.rows.len()
    }

    fn band(&self, id: WindowId) -> Option<&Band> {
        self.bands
            .iter()
            .find(|band| self.rows[band.rows.clone()].iter().any(|r| r.id == id))
    }

    fn strip(
        &mut self,
        layout: &Layout,
        width: u32,
        height: Option<u32>,
        tiled: impl Fn(WindowId) -> Option<Limits>,
        edit: Edit,
    ) -> Result<(), CoordinateOverflow> {
        let mut x = 0_i64;
        for column in &layout.strip.columns {
            let rows = self.extend(&column.rows, &tiled);
            if rows.is_empty() {
                continue;
            }
            let group = &mut self.rows[rows.clone()];
            if let (false, Some(height), Some((id, ratio))) = (column.tabbed, height, column.height)
            {
                request_height(group, id, ratio, height, layout.gaps.inner);
            }
            let (min, max) = widths(group);
            let requested = match edit {
                Edit::Column {
                    window,
                    width: size,
                    ..
                } if column.rows.contains(&window) => size.min(width),
                _ => column.preset.resolve(width),
            };
            let width = requested.clamp(min, max);
            self.bands.push(Band {
                rows,
                x,
                width,
                tab: column.tabbed.then_some(column.selected),
            });
            x = x
                .checked_add(i64::from(width) + i64::from(layout.gaps.inner))
                .ok_or(CoordinateOverflow)?;
        }
        Ok(())
    }

    fn master(
        &mut self,
        layout: &Layout,
        order: &Order,
        settings: &MasterSplit,
        width: u32,
        tiled: impl Fn(WindowId) -> Option<Limits>,
        edit: Edit,
    ) -> Option<Divider> {
        let rows = self.extend(&order.windows, tiled);
        if rows.is_empty() {
            return None;
        }
        let split = match edit {
            Edit::Masters { count, .. } => count,
            _ => settings.count.unwrap_or(layout.masters).get(),
        };
        if split >= rows.end {
            self.bands.push(Band {
                rows,
                x: 0,
                width,
                tab: None,
            });
            return None;
        }
        let (left, right) = self.rows.split_at(split);
        let deck = layout.mode == Mode::Deck;
        let ratio = match edit {
            Edit::Split(ratio) | Edit::Masters { ratio, .. } => ratio,
            _ => settings.ratio.unwrap_or(layout.ratio),
        };
        let Partition {
            before: a,
            gap,
            space,
            ..
        } = Partition::new(
            width,
            layout.gaps.inner,
            widths(left),
            widths(right),
            ratio,
            width < 2 && right.iter().any(|r| Some(r.id) == order.focus),
        );
        // When the divider itself can't fit, propose both lanes at their
        // full one-unit extent. Pick a mapped side after fitting the stack.
        let collapsed = deck && space == 1;
        self.bands.push(Band {
            rows: 0..split,
            x: 0,
            width: if collapsed { 1 } else { a },
            tab: None,
        });
        self.bands.push(Band {
            rows: split..rows.end,
            x: if collapsed { 0 } else { i64::from(a + gap) },
            width: if collapsed { 1 } else { space - a },
            tab: deck.then(|| {
                let deck = &layout.deck;
                deck.selected
                    .filter(|&id| deck.substitute.is_none() || right.iter().any(|row| row.id == id))
                    .or(deck.substitute)
                    .or(order.focus)
                    .unwrap_or(right[0].id)
            }),
        });
        (space >= 2).then_some(Divider {
            left: a,
            space,
            revision: settings.revision,
        })
    }

    fn balanced(
        &mut self,
        layout: &Layout,
        view: Rect,
        tiled: impl Fn(WindowId) -> Option<Limits>,
    ) {
        let count = self.extend(&layout.grid.windows, tiled).len();
        if count == 0 {
            return;
        }
        let wide = (count - 1).isqrt() + 1;
        let columns = if view.size.width() >= view.size.height() {
            wide
        } else {
            count.div_ceil(wide)
        };
        // Fill columns in order. Distribute extra rows at the leading
        // edge, so the final column isn't a stack of empty cells.
        let boundary = |i: usize| i * (count / columns) + i.min(count % columns);
        let group = |i| boundary(i)..boundary(i + 1);
        let rows = &self.rows;
        let (gap, sizes) = spans(
            columns,
            view.size.width(),
            layout.gaps.inner,
            |i| widths(&rows[group(i)]),
            |i| {
                rows[group(i)]
                    .iter()
                    .any(|row| Some(row.id) == layout.grid.focus)
            },
        );
        self.bands.reserve(columns);
        let mut x = 0;
        for (i, width) in sizes.enumerate() {
            self.bands.push(Band {
                rows: group(i),
                x,
                width,
                tab: None,
            });
            x += i64::from(width) + i64::from(gap);
        }
    }

    /// Preserve an anchor by identity, not by absolute strip distance.
    /// Inserting or removing earlier columns therefore doesn't move the
    /// anchored edge.
    fn scroll(
        &self,
        layout: &Layout,
        view: Rect,
        pan: Option<i32>,
        tiled: impl Fn(WindowId) -> bool,
        edit: Edit,
    ) -> Result<Scroll, CoordinateOverflow> {
        let strip = &layout.strip;
        let first = &self.bands[0];
        let last = self.bands.last().unwrap();
        let width = i64::from(view.size.width());
        let extent = last.x + i64::from(last.width);
        let projected = |id| {
            if tiled(id) {
                Some(id)
            } else {
                strip.successor(strip.column(id)?, &tiled)
            }
        };
        let (id, focus) = strip
            .focus
            .and_then(projected)
            .and_then(|id| Some((id, self.band(id)?)))
            .unwrap_or((self.rows[first.rows.start].id, first));
        let centered = if self.bands.len() == 1 {
            layout.center_lone
        } else {
            layout.center == Center::Always || (layout.center == Center::Overflow && extent > width)
        };
        let pin = match edit {
            Edit::Column { window, x, .. } => Some((window, x)),
            _ => None,
        };
        let prior = if matches!(strip.reveal, Some(Reveal::Move { .. })) {
            // The drop has already reordered the bands. Applying a preview
            // delta to the moved anchor's new coordinate would pan twice.
            strip.offset
        } else {
            pin.or(strip.anchor)
                .and_then(|(id, x)| Some(self.band(projected(id)?)?.x.saturating_sub(x)))
                .unwrap_or(0)
        };
        let movement = if pin.is_some() {
            Some(0)
        } else {
            strip.panned(pan.unwrap_or_default())
        };
        if let Some(delta) = movement {
            // Centering can put a legitimate anchor beyond either flush edge.
            // Keep existing padding, but never let a gesture add more. Bound
            // it by today's column sizes in case the strip has since shrunk.
            let end = (extent - width).max(0);
            let (start, end) = if pin.is_some() || strip.pinned {
                // Keep at least one visible unit at either extreme.
                (prior.clamp(1 - width, 0), prior.clamp(end, extent - 1))
            } else if centered {
                let leading = (width - i64::from(first.width)).max(0) / 2;
                let trailing = (width - i64::from(last.width) + 1).max(0) / 2;
                (
                    prior.clamp(-leading, 0),
                    prior.clamp(end, end.max(extent - width + trailing)),
                )
            } else {
                (0, end)
            };
            // Every tile, including an offscreen one, has a signed origin.
            // Since band positions increase monotonically, bounding the two
            // outer origins is sufficient for the entire strip.
            let x = i64::from(view.origin.x);
            let start = start.max(last.x - (i64::from(i32::MAX) - x));
            let end = end.min(x - i64::from(i32::MIN));
            if start > end {
                return Err(CoordinateOverflow);
            }
            let mut offset = prior.saturating_add(delta).clamp(start, end);
            if let Some(Reveal::Move { window, beside }) = strip.reveal
                && let Some(band) = self.band(window)
            {
                let mut flush = band.x + i64::from(band.width) - width;
                let mut leading = band.x;
                // Expulsion can put the old group on either side. Only
                // include it when both constrained columns and their gap fit.
                if let Some(other) = beside.and_then(|id| self.band(id)) {
                    let start = leading.min(other.x);
                    let end = flush.max(other.x + i64::from(other.width) - width);
                    if end <= start {
                        leading = start;
                        flush = end;
                    }
                }
                offset = if band.rows.len() > 1 && flush > band.x {
                    // A narrower row can end before the oversized band's
                    // center.
                    band.x
                } else {
                    offset.clamp(flush.min(leading), flush.max(leading))
                }
                .clamp(start, end);
            }
            let anchor = self
                .bands
                .iter()
                .find(|b| b.x + i64::from(b.width) > offset)
                .unwrap();
            let travel = (pan.is_some() && strip.reveal.is_none() && strip.pan.unwrap_or(0) == 0)
                .then(|| Travel {
                    base: prior - offset,
                    start: start - offset,
                    end: end - offset,
                });
            return Ok(Scroll {
                offset,
                anchor: self.rows[anchor.rows.start].id,
                travel,
            });
        }
        let slack = width - i64::from(focus.width);
        let offset = if centered {
            let centered = focus.x - slack.div_euclid(2);
            if slack < 0 && focus.rows.len() > 1 {
                // Keep the shared width and origin stable across row changes.
                // A small capped member still needs to be visible when its
                // sibling's minimum forces the band beyond the viewport.
                let narrowest = self.rows[focus.rows.clone()]
                    .iter()
                    .map(|row| row.limits.max.width())
                    .min()
                    .unwrap();
                centered.min(focus.x + (i64::from(narrowest) - width).max(0))
            } else {
                centered
            }
        } else {
            prior
                .clamp(focus.x - slack.max(0), focus.x)
                .clamp(0, (extent - width).max(0))
        };
        Ok(Scroll {
            offset,
            anchor: id,
            travel: None,
        })
    }
}

fn widths(rows: &[Row]) -> (u32, u32) {
    width_range(rows.iter().map(|row| row.limits))
}

fn width_range(limits: impl Iterator<Item = Limits>) -> (u32, u32) {
    limits.fold((1, 1), |(min, max), bounds| {
        (min.max(bounds.min.width()), max.max(bounds.max.width()))
    })
}

/// Proposing an anchor is separate from accepting it. A passive projection
/// must never affect the next frame, even if its pan was clamped.
pub(crate) struct Projection {
    pub(crate) plan: Plan,
    pub(crate) travel: Option<Travel>,
    handoff_failed: bool,
    manual_pan: bool,
    deck: Option<WindowId>,
    anchor: Option<(WindowId, i64)>,
    offset: i64,
    pub(super) view: Option<Rect>,
    // Only populated if client minimums exceed the space for their rows.
    // The crop spans the entire scroll axis, even for an offscreen cell.
    pub(crate) row_clips: BTreeMap<WindowId, Option<Rect>>,
    pub(super) divider: Option<Divider>,
    pub(super) cut: Option<Cut>,
}

impl Projection {
    // Rows that have no cell and unselected tabs are not travelling tiles,
    // even if their constrained size would put them inside the viewport.
    pub(crate) fn strip(&self) -> Option<(Rect, impl Iterator<Item = &Slot>)> {
        let viewport = self.view.filter(|_| self.plan.mode.is_strip())?;
        let tiles = self.plan.slots.iter().filter(|slot| {
            slot.layer == Layer::Tile
                && slot.tab != Some(Tab::Hidden)
                && !matches!(self.row_clips.get(&slot.window), Some(None))
        });
        Some((viewport, tiles))
    }
}

impl Layout {
    pub(super) fn current_projection(
        &self,
        output: Rect,
    ) -> Result<Projection, CoordinateOverflow> {
        self.project(
            output,
            None,
            |_, p| p.visible.then_some(p.limits),
            |id| self.mapping(id),
        )
    }

    /// Project one logical output. No anchor or pan is consumed on failure.
    /// Use `Scale::pixels` on the resulting rectangles and clips per output.
    pub fn solve(&mut self, output: Rect) -> Result<Plan, CoordinateOverflow> {
        let projection = self.propose(output)?;
        self.accept(&projection);
        Ok(projection.plan)
    }

    pub(crate) fn propose(&mut self, output: Rect) -> Result<Projection, CoordinateOverflow> {
        let mut projection = self.current_projection(output)?;
        if projection.anchor.is_some()
            && let Some(Reveal::Handoff(owner)) = self.strip.reveal
            && self.tiled(owner)
        {
            let client = self.mapping(owner);
            // A successful reveal may adjust the strip to compute a new
            // projection. Leave it speculative until the scene accepts it.
            let anchor = self.strip.anchor;
            let pan = self.strip.pan;
            projection.handoff_failed = !client.live()
                || !self.keep_visible(
                    output,
                    owner,
                    |rect, clip| client.fits(rect, clip),
                    &mut projection,
                );
            self.strip.anchor = anchor;
            self.strip.pan = pan;
        }
        Ok(projection)
    }

    pub(crate) fn accept(&mut self, projection: &Projection) {
        if projection.handoff_failed {
            return;
        }
        let opening = self.deck.opening.take();
        // Pin the mapped fallback too. An earlier provisional slot must
        // not take the stack when its first buffer eventually arrives.
        if let Some(selected) = projection.deck {
            if opening == Some(selected) {
                self.select_deck(selected);
            } else if self
                .deck
                .selected
                .is_some_and(|id| id != selected && self.deck_master(id))
            {
                self.deck.substitute = Some(selected);
            } else {
                self.deck.selected = Some(selected);
                self.deck.substitute = None;
            }
        }
        if let Some(anchor) = projection.anchor {
            self.strip.anchor = Some(anchor);
            self.strip.offset = projection.offset;
            self.strip.reveal = None;
            self.strip.pan = projection.manual_pan.then_some(0);
        }
    }

    /// `limits` describes the eligible placements in this snapshot. Inactive
    /// workspaces may have different limits from the last published solve.
    pub(crate) fn project(
        &self,
        output: Rect,
        pan: Option<i32>,
        limits: impl Fn(WindowId, &super::Placement) -> Option<Limits>,
        mapping: impl FnMut(WindowId) -> Mapping,
    ) -> Result<Projection, CoordinateOverflow> {
        self.project_edit(output, pan, limits, mapping, Edit::Current)
    }

    pub(super) fn project_edit(
        &self,
        output: Rect,
        pan: Option<i32>,
        limits: impl Fn(WindowId, &super::Placement) -> Option<Limits>,
        mut mapping: impl FnMut(WindowId) -> Mapping,
        edit: Edit,
    ) -> Result<Projection, CoordinateOverflow> {
        let work = self.reserved.apply(output)?;
        let mut projection = Projection {
            plan: Plan {
                mode: self.mode,
                work,
                slots: Vec::new(),
            },
            travel: None,
            handoff_failed: false,
            manual_pan: self.strip.pan.is_some(),
            deck: None,
            anchor: None,
            offset: 0,
            view: None,
            row_clips: BTreeMap::new(),
            divider: None,
            cut: None,
        };
        let plan = &mut projection.plan;
        if let Some((window, expansion)) = self.expansion
            && !self.summoned(window)
            && limits(window, &self.tiles[&window].placement).is_some()
        {
            let (layer, bounds) = match expansion {
                Expansion::Maximized => (Layer::Maximized, work),
                Expansion::Fullscreen => (Layer::Fullscreen, Some(output)),
            };
            if let Some(rect) = bounds {
                plan.slots.push(Slot {
                    window,
                    layer,
                    tab: None,
                    rect,
                    clip: Some(rect),
                });
            }
            self.project_overlays(plan, limits, edit)?;
            return Ok(projection);
        }
        let Some(work) = work else {
            return Ok(projection);
        };
        let tiled = |id| {
            let p = &self.tiles[&id].placement;
            if p.floating.is_none() && !self.summoned(id) {
                limits(id, p)
            } else {
                None
            }
        };
        let view = self.viewport(work, tiled)?;
        projection.view = Some(view);
        plan.slots.reserve(self.tiles.len());
        let mut grid = Grid::default();
        let view = self.mode.rect(view);
        let tiled = |id| tiled(id).map(|bounds| self.mode.limits(bounds));
        let width = view.size.width();
        let focus = match self.mode {
            Mode::Scroll | Mode::Vertical => {
                grid.strip(self, width, Some(view.size.height()), tiled, edit)?;
                self.strip.focus
            }
            Mode::Master | Mode::Deck => {
                let (order, settings) = self.master_layout();
                projection.divider = grid.master(self, order, settings, width, tiled, edit);
                match edit {
                    Edit::Masters { window, .. } => Some(window),
                    _ => order.focus,
                }
            }
            Mode::Grid => {
                grid.balanced(self, view, tiled);
                self.grid.focus
            }
            Mode::Split => {
                projection.cut =
                    self.split
                        .project(&mut plan.slots, view, self.gaps.inner, tiled, edit)?;
                self.split.focus
            }
            Mode::Monocle => {
                let members = self
                    .monocle
                    .windows
                    .iter()
                    .filter_map(|&id| Some((id, tiled(id)?)));
                plan.stack(members, self.monocle.focus, None, view, view, &mut mapping);
                self.monocle.focus
            }
        };
        let mut offset = 0;
        if self.mode.is_strip() && !grid.bands.is_empty() {
            let scroll = grid.scroll(self, view, pan, |id| tiled(id).is_some(), edit)?;
            let id = scroll.anchor;
            offset = scroll.offset;
            projection.travel = scroll.travel;
            projection.offset = offset;
            projection.anchor = Some((id, grid.band(id).unwrap().x - offset));
        }
        for band in grid.bands {
            let x = (band.x - offset)
                .checked_add(view.origin.x.into())
                .ok_or(CoordinateOverflow)?;
            let rows = &grid.rows[band.rows];
            if let Some(selected) = band.tab {
                let column = Rect {
                    origin: point(x, i64::from(view.origin.y))?,
                    size: Size::new(band.width, view.size.height()).unwrap(),
                };
                let members = rows.iter().map(|r| (r.id, r.limits));
                // A demoted keyboard owner becomes the selected tab.
                let request = match edit {
                    Edit::Masters { window, .. } => Some(window),
                    _ => self.deck.opening,
                };
                let active = projection.plan.stack(
                    members,
                    Some(selected),
                    request,
                    column,
                    view,
                    &mut mapping,
                );
                if self.mode == Mode::Deck {
                    projection.deck = active;
                }
            } else if self.mode == Mode::Deck && rows.len() > view.size.height() as usize {
                let column = Rect {
                    origin: point(x, i64::from(view.origin.y))?,
                    size: Size::new(band.width, view.size.height()).unwrap(),
                };
                projection
                    .plan
                    .crushed_masters(rows, column, focus, &mut mapping)?;
            } else {
                projection.split(rows, x, band.width, view, self.gaps.inner, focus)?;
            }
        }
        let plan = &mut projection.plan;
        if width == 1
            && let Some(active) = projection.deck
        {
            // Neither a proposal nor an unpaintable master can reserve the
            // only pixel. Keep proposals clipped in for initial configures.
            let stack = self.deck.opening == Some(active)
                || focus == Some(active)
                || !plan.slots.iter().any(|slot| {
                    slot.tab.is_none()
                        && slot
                            .clip
                            .is_some_and(|clip| mapping(slot.window).fits(slot.rect, clip))
                });
            for slot in &mut plan.slots {
                if slot.tab.is_none() == stack
                    && slot
                        .clip
                        .is_some_and(|clip| mapping(slot.window).fits(slot.rect, clip))
                {
                    slot.clip = None;
                }
            }
        }
        let mut raised = None;
        for (window, tile) in self.float_order() {
            let p = &tile.placement;
            if let Some(request) = p.floating
                && tile.pinned_from.is_none()
                && !self.summoned(window)
                && let Some(limits) = limits(window, p)
            {
                let slot = floating(window, request, limits, work, edit)?;
                if Some(window) == self.raised {
                    raised = Some(slot);
                } else {
                    plan.slots.push(slot);
                }
            }
        }
        plan.slots.extend(raised);
        self.project_overlays(plan, limits, edit)?;
        Ok(projection)
    }

    fn project_overlays(
        &self,
        plan: &mut Plan,
        limits: impl Fn(WindowId, &super::Placement) -> Option<Limits>,
        edit: Edit,
    ) -> Result<(), CoordinateOverflow> {
        let Some(work) = plan.work else {
            return Ok(());
        };
        for &window in &self.pins {
            let placement = &self.tiles[&window].placement;
            if !self.summoned(window)
                && let Some(limits) = limits(window, placement)
            {
                let request = placement.floating.expect("pin has floating bounds");
                plan.slots
                    .push(floating(window, request, limits, work, edit)?);
            }
        }
        if let Some((window, request)) = self.scratchpad
            && let Some(limits) = limits(window, &self.tiles[&window].placement)
        {
            plan.slots
                .push(floating(window, request, limits, work, edit)?);
        }
        Ok(())
    }

    fn viewport(
        &self,
        work: Rect,
        tiled: impl Fn(WindowId) -> Option<Limits>,
    ) -> Result<Rect, CoordinateOverflow> {
        let single = self.gaps.single.is_some()
            && match self.mode {
                Mode::Monocle => true,
                Mode::Scroll | Mode::Vertical => {
                    self.strip
                        .columns
                        .iter()
                        .flat_map(|c| {
                            c.rows
                                .iter()
                                .filter(|&&id| tiled(id).is_some())
                                .take(if c.tabbed { 1 } else { 2 })
                        })
                        .take(2)
                        .count()
                        == 1
                }
                Mode::Master | Mode::Deck | Mode::Grid | Mode::Split => {
                    self.tiles
                        .keys()
                        .filter(|&&id| tiled(id).is_some())
                        .take(2)
                        .count()
                        == 1
                }
            };
        let outer = if single {
            self.gaps.single.unwrap()
        } else {
            self.gaps.outer
        };
        let x = outer.min((work.size.width() - 1) / 2);
        let y = outer.min((work.size.height() - 1) / 2);
        Ok(Insets {
            left: x,
            right: x,
            top: y,
            bottom: y,
        }
        .apply(work)?
        .unwrap())
    }

    /// Clamp cumulative manual movement against the current solved anchor.
    /// Use the returned displacement, not the overshot request, for the next
    /// autoscroll tick. No plan, frame or anchor is published.
    pub fn clamp_pan(&self, output: Rect, delta: i32) -> Option<i32> {
        if !self.mode.is_strip() || self.active_expansion().is_some() {
            return None;
        }
        let (grid, view) = self.strip_grid(output)?;
        let offset = |pan| grid.scroll(self, view, pan, |id| self.tiled(id), Edit::Current);
        let movement = offset(Some(delta)).ok()?.offset - offset(None).ok()?.offset;
        movement.try_into().ok()
    }
}

fn spacing(count: u32, extent: u32, inner: u32, minimum: u32) -> (u32, u32) {
    let gap = inner.min(extent.saturating_sub(minimum) / (count - 1).max(1));
    (gap, extent - (count - 1) * gap)
}

struct Height {
    row: usize,
    budget: u32,
    min: u32,
    max: u32,
}

/// Leave a feasible budget for the remaining rows, including when every
/// sibling is capped. Keyboard steps use the same limits as projection.
fn height_range(rows: &[Row], id: WindowId, height: u32, inner: u32) -> Option<Height> {
    let count = u32::try_from(rows.len()).unwrap_or(u32::MAX);
    if count < 2 {
        return None;
    }
    let mut requested = None;
    let (mut other_min, mut other_max) = (0_u32, 0_u32);
    for (i, row) in rows.iter().enumerate() {
        if row.id == id {
            requested = Some(i);
        } else {
            other_min = other_min.saturating_add(row.limits.min.height());
            other_max = other_max.saturating_add(row.limits.max.height());
        }
    }
    let row = requested?;
    let limits = rows[row].limits;
    let minimum = limits.min.height().saturating_add(other_min);
    if minimum > height {
        // Defer to the normal focused clipping policy for impossible minima.
        return None;
    }
    let (_, budget) = spacing(count, height, inner, minimum);
    let max = limits.max.height().min(budget - other_min);
    let min = limits
        .min
        .height()
        .max(budget.saturating_sub(other_max))
        .min(max);
    Some(Height {
        row,
        budget,
        min,
        max,
    })
}

fn request_height(rows: &mut [Row], id: WindowId, ratio: Ratio, height: u32, inner: u32) {
    let Some(range) = height_range(rows, id, height, inner) else {
        return;
    };
    let limits = &mut rows[range.row].limits;
    let fixed = ratio.of(range.budget).clamp(range.min, range.max);
    limits.min = Size::new(limits.min.width(), fixed).unwrap();
    limits.max = Size::new(limits.max.width(), fixed).unwrap();
}

/// Divide one nonempty axis. Give up gaps before minima. If even the
/// minima don't fit, constrain the client size but clip to a fair cell.
fn spans(
    len: usize,
    extent: u32,
    inner: u32,
    limits: impl Fn(usize) -> (u32, u32),
    focused: impl Fn(usize) -> bool,
) -> (u32, impl Iterator<Item = u32>) {
    let count = u32::try_from(len).unwrap_or(u32::MAX);
    let minimum = (0..len).fold(0_u32, |sum, i| sum.saturating_add(limits(i).0));
    let (gap, budget) = spacing(count, extent, inner, minimum);
    let bounds = move |i| {
        let (min, max) = limits(i);
        (if minimum <= extent { min } else { 0 }, max)
    };
    let total = |level: u32| {
        (0..len).fold(0_u32, |sum, i| {
            let (min, max) = bounds(i);
            sum.saturating_add(level.clamp(min, max))
        })
    };
    let mut level = budget / count;
    let used = total(level);
    // Redistribute capped shares before handing out the final single
    // units. The equal-share case needs no bisection.
    let mut remainder =
        if used > budget || (used < budget && level < budget && total(level + 1) <= budget) {
            let mut high = budget;
            level = 0;
            while level < high {
                let mid = level + (high - level).div_ceil(2);
                if total(mid) <= budget {
                    level = mid;
                } else {
                    high = mid - 1;
                }
            }
            budget - total(level)
        } else {
            budget - used
        };
    let priority = if level == 0 {
        (0..len).find(|&i| focused(i))
    } else {
        None
    };
    if priority.is_some() {
        remainder -= 1;
    }
    let cells = (0..len).map(move |i| {
        let (min, max) = bounds(i);
        if Some(i) == priority {
            1
        } else if remainder != 0 && min <= level && level < max {
            remainder -= 1;
            level + 1
        } else {
            level.clamp(min, max)
        }
    });
    (gap, cells)
}

impl Plan {
    /// Keep hidden tiles in navigation order, with no paint or hit area.
    /// Proposals get a configure without displacing a mapped incumbent.
    fn stack(
        &mut self,
        members: impl Iterator<Item = (WindowId, Limits)>,
        preferred: Option<WindowId>,
        opening: Option<WindowId>,
        bounds: Rect,
        view: Rect,
        mut mapping: impl FnMut(WindowId) -> Mapping,
    ) -> Option<WindowId> {
        let tabs = self.mode != Mode::Monocle;
        let mut selected = None;
        let mut count = 0;
        for (window, limits) in members {
            let rect = Rect {
                origin: bounds.origin,
                size: limits.constrain(bounds.size.width(), bounds.size.height()),
            };
            let mut clip = rect.intersection(view);
            let client = mapping(window);
            // Bars alone cannot occupy the stack or take an arrow-key stop.
            // Keep the proposed cell so the client can receive a usable size.
            let live = client.live()
                && (self.mode != Mode::Deck || clip.is_none_or(|crop| client.fits(rect, crop)));
            if live {
                count += 1;
                // A paintable first map outranks the saved tab, which in
                // turn outranks the first available fallback.
                let rank = (Some(window) == opening, Some(window) == preferred);
                if selected.is_none_or(|(_, _, best)| rank > best) {
                    if let Some((previous, ..)) = selected.replace((self.slots.len(), count, rank))
                    {
                        self.slots[previous].clip = None;
                    }
                } else {
                    clip = None;
                }
            }
            self.slots.push(Slot {
                window,
                layer: Layer::Tile,
                tab: (tabs && live).then_some(Tab::Hidden),
                rect: self.mode.rect(rect),
                clip: clip.map(|area| self.mode.rect(area)),
            });
        }
        let (index, position, _) = selected?;
        if tabs {
            self.slots[index].tab = Some(Tab::Active { position, count });
        }
        Some(self.slots[index].window)
    }

    // Fewer vertical units than masters. Propose one-unit cells to all
    // clients, but allocate them only to rows that can actually paint.
    fn crushed_masters(
        &mut self,
        rows: &[Row],
        column: Rect,
        focus: Option<WindowId>,
        mut mapping: impl FnMut(WindowId) -> Mapping,
    ) -> Result<(), CoordinateOverflow> {
        let width = column.size.width();
        let mut left = column.size.height();
        let start = self.slots.len();
        let mut reserve = false;
        for row in rows {
            let rect = Rect {
                origin: column.origin,
                size: row.limits.constrain(width, 1),
            };
            let clip = Rect {
                origin: column.origin,
                size: Size::new(width.min(rect.size.width()), 1).unwrap(),
            };
            let paints = mapping(row.id).fits(rect, clip);
            reserve |= paints && Some(row.id) == focus;
            self.slots.push(Slot {
                window: row.id,
                layer: Layer::Tile,
                tab: None,
                rect,
                // A nonpainting row needs only a configure at its proposed
                // origin. The second pass gives real rows disjoint clips.
                clip: (!paints).then_some(clip),
            });
        }
        let mut y = i64::from(column.origin.y);
        for slot in &mut self.slots[start..] {
            if slot.clip.is_some() {
                continue;
            }
            if Some(slot.window) == focus {
                reserve = false;
            }
            if left <= u32::from(reserve) {
                continue;
            }
            slot.rect.origin = point(i64::from(column.origin.x), y)?;
            slot.clip = Some(Rect {
                origin: slot.rect.origin,
                size: Size::new(width.min(slot.rect.size.width()), 1).unwrap(),
            });
            left -= 1;
            y += 1;
        }
        Ok(())
    }
}

impl Projection {
    fn split(
        &mut self,
        rows: &[Row],
        x: i64,
        width: u32,
        view: Rect,
        inner: u32,
        focus: Option<WindowId>,
    ) -> Result<(), CoordinateOverflow> {
        let (gap, cells) = spans(
            rows.len(),
            view.size.height(),
            inner,
            |i| (rows[i].limits.min.height(), rows[i].limits.max.height()),
            |i| Some(rows[i].id) == focus,
        );
        let mut y = i64::from(view.origin.y);
        for (row, cell) in rows.iter().zip(cells) {
            let origin = point(x, y)?;
            let rect = Rect {
                origin,
                size: row.limits.constrain(width, cell),
            };
            let clip = Size::new(width, cell)
                .and_then(|size| rect.intersection(Rect { origin, size }))
                .and_then(|bounds| bounds.intersection(view));
            if self.plan.mode.is_strip() && cell < rect.size.height() {
                let crop = Size::new(view.size.width(), cell).map(|size| {
                    self.plan.mode.rect(Rect {
                        origin: Point {
                            x: view.origin.x,
                            y: origin.y,
                        },
                        size,
                    })
                });
                self.row_clips.insert(row.id, crop);
            }
            self.plan.slots.push(Slot {
                window: row.id,
                layer: Layer::Tile,
                tab: None,
                rect: self.plan.mode.rect(rect),
                clip: clip.map(|area| self.plan.mode.rect(area)),
            });
            y += i64::from(cell) + i64::from(gap);
        }
        Ok(())
    }
}

fn floating(
    window: WindowId,
    request: Rect,
    limits: Limits,
    work: Rect,
    edit: Edit,
) -> Result<Slot, CoordinateOverflow> {
    let request = match edit {
        Edit::Float { window: id, offset } if window == id => offset,
        _ => request,
    };
    let size = limits.constrain(request.size.width(), request.size.height());
    // Leave a reachable 32-unit title-bar handle, reduced for tiny windows or
    // outputs. Preserve the requested offset for a later, larger work area.
    let handle = i64::from(32.min(size.width()).min(work.size.width()));
    let title = i64::from(32.min(size.height()).min(work.size.height()));
    let left = i64::from(work.origin.x);
    let top = i64::from(work.origin.y);
    let x = (left + i64::from(request.origin.x)).clamp(
        left + handle - i64::from(size.width()),
        work.right() - handle,
    );
    let y = (top + i64::from(request.origin.y)).clamp(top, work.bottom() - title);
    let rect = Rect {
        origin: point(x, y)?,
        size,
    };
    Ok(Slot {
        window,
        layer: Layer::Float,
        tab: None,
        rect,
        clip: rect.intersection(work),
    })
}
