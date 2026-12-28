//! Pages belong to one grab on one output. Never hit the requested page
//! ahead of its flip or recompute the target from a newly sorted tag list.

use std::io::{self, Write};

use yambaru_core::control::GrabId;
use yambaru_core::drag::{Indicator, Kind};
use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_core::{Desktop, OutputId, WorkspaceId};

use super::{
    ACTIVE, Foreground, GAP, HEIGHT, IDLE, INVALID, MARGIN, State, Targets, URGENT, VALID, VIEW,
    WIDTH, Workspaces, badge,
};

#[derive(Clone, Copy)]
pub(in crate::session::workspaces) struct Shelf {
    grab: GrabId,
    page: usize,
    pages: usize,
    pager: Option<Rect>,
}

impl Workspaces {
    fn page(&self, head: OutputId, grab: GrabId) -> usize {
        self.pages
            .get(&head)
            .filter(|(key, _)| *key == grab)
            .map_or(0, |&(_, index)| index)
    }

    pub(in crate::session::workspaces) fn shelf_current(
        &self,
        head: OutputId,
        targets: &Targets,
    ) -> bool {
        targets.shelf.is_none_or(|s| {
            self.scene.control().grab() == Some(s.grab)
                && self.page(head, s.grab).min(s.pages - 1) == s.page
        })
    }

    pub(in crate::session::workspaces) fn shelf_changed(
        &self,
        head: OutputId,
        targets: &Targets,
    ) -> bool {
        let Some(next) = targets.shelf else {
            return false;
        };
        self.shelf_current(head, targets)
            && self
                .displayed_targets(head)
                .and_then(|old| old.shelf)
                .is_some_and(|old| old.grab == next.grab && old.page != next.page)
    }
}

impl State {
    pub(in crate::session) fn scroll_shelf(&mut self, delta: f64) -> bool {
        if delta == 0. || !matches!(self.drag_kind(), Some(Kind::Move | Kind::Share)) {
            return false;
        }
        let lab = self.workspaces.as_mut().expect("workspace drag");
        let location = self.pointer.current_location().to_i32_floor::<i32>();
        let point = Point {
            x: location.x,
            y: location.y,
        };
        let Some(&(head, _)) = lab
            .heads
            .values()
            .find(|(_, spec)| spec.area.contains(point))
        else {
            return false;
        };
        let Some(targets) = lab.displayed_targets(head) else {
            return false;
        };
        let Some(shelf) = targets.shelf else {
            return false;
        };
        if shelf.pages <= 1
            || Some(shelf.grab) != lab.scene.control().grab()
            || !(shelf.pager.is_some_and(|r| r.contains(point))
                || targets.indicators.iter().any(|(r, _)| r.contains(point)))
        {
            return false;
        }
        let current = lab.page(head, shelf.grab).min(shelf.pages - 1);
        let step = if delta > 0. { 1 } else { shelf.pages - 1 };
        lab.pages
            .insert(head, (shelf.grab, (current + step) % shelf.pages));
        self.dirty = true;
        true
    }
}

// A horizontal group pins the active workspace and fills the remaining
// columns in desktop order. Each wheel step reveals another band of tags
// in these columns, then the next group. No retained list of destinations.
struct Grid {
    margin: i32,
    width: i32,
    columns: usize,
    active: usize,
}

impl Grid {
    fn tag_rows(area: Rect) -> usize {
        let height = area.size.height();
        let fit = height.saturating_sub(HEIGHT as u32) / (HEIGHT + GAP) as u32;
        fit.min((height / 100).clamp(1, 4)) as usize
    }

    fn new(area: Rect, active: usize, minimum: i32, capacity: usize) -> Option<Self> {
        // Reserve the rows counted by pagination before adding gutters.
        // Below two lines keep the full width for workspace-only pages.
        let lines = HEIGHT + capacity.max(1) as i32 * (HEIGHT + GAP);
        let margin = MARGIN
            .min((area.size.width() as i32 - minimum) / 2)
            .min((area.size.height() as i32 - lines) / 2)
            .max(0);
        let usable = area.size.width() as i32 - 2 * margin;
        let width = ((usable - GAP) / 2).clamp(minimum, WIDTH).min(usable);
        if width < 36 || area.size.height() < HEIGHT as u32 {
            return None;
        }
        let columns = ((usable + GAP) / (width + GAP)) as usize;
        Some(Self {
            margin,
            width,
            columns,
            active,
        })
    }

    fn group(&self, index: usize) -> usize {
        if self.columns == 1 {
            return index;
        }
        (index - usize::from(index > self.active)) / (self.columns - 1)
    }

    fn page(
        &self,
        desktop: &Desktop,
        list: &[WorkspaceId],
        request: usize,
        rows: usize,
    ) -> (usize, usize, usize) {
        let mut pages = 0;
        let mut visible = (0, 0);
        let mut group = 0;
        let mut count = 1;
        for (index, &id) in list.iter().enumerate() {
            let next = self.group(index);
            if next > group && (index != self.active || self.columns == 1) {
                pages += count;
                group = next;
                count = 1;
            }
            if rows != 0 {
                count = count.max(desktop.subscriptions(id).count().div_ceil(rows));
            }
            if request >= pages {
                visible = (group, (request - pages).min(count - 1));
            }
        }
        (visible.0, visible.1, pages + count)
    }
}

fn format<'a>(buf: &'a mut [u8; 64], args: std::fmt::Arguments<'_>) -> &'a str {
    let mut out = &mut buf[..];
    out.write_fmt(args).expect("ordinal and page counts fit");
    let used = 64 - out.len();
    str::from_utf8(&buf[..used]).unwrap()
}

// The ordinal is the stable visual distinction between abbreviated labels.
// Never ellipsize an ordinal, or run it into the digits of a numeric name.
// Prefer a complete literal key to an ordinal that would truncate the key.
fn compact<'a>(
    prefix: &'a str,
    caption: Caption<'_>,
    cells: i32,
    name_cells: i32,
) -> Option<&'a str> {
    let cells = usize::try_from(cells).ok()?;
    if cells == 0 {
        return None;
    }
    let literal = matches!(caption, Caption::Tag(_)) && name_cells <= cells as i32;
    let need = if literal {
        name_cells as usize
    } else {
        name_cells.min(2) as usize
    };
    if prefix.len() + need <= cells {
        return Some(prefix);
    }
    let numeric = caption.text().starts_with(|c: char| c.is_ascii_digit());
    if !numeric && prefix.trim_end().len() + need <= cells {
        return Some(prefix.trim_end());
    }
    if literal {
        return Some("");
    }
    let suffix = prefix.trim_start_matches(|c: char| !c.is_ascii_digit());
    let digits = suffix.trim_end_matches(['>', ' ']);
    if digits.len() > cells {
        return None;
    }
    if digits.len() == cells {
        return Some(digits);
    }
    if suffix.ends_with("> ") {
        return Some(suffix.trim_end());
    }
    if numeric || suffix.len() + need <= cells {
        return Some(suffix);
    }
    Some(digits)
}

#[derive(Clone, Copy)]
enum Caption<'a> {
    Workspace(&'a str),
    Tag(&'a str),
}

impl<'a> Caption<'a> {
    fn text(self) -> &'a str {
        match self {
            Self::Workspace(name) | Self::Tag(name) => name,
        }
    }
}

impl Foreground<'_> {
    pub(super) fn destinations(&mut self, targets: &mut Targets) -> io::Result<()> {
        let desktop = self.lab.scene.desktop();
        let area = self.spec.area;
        let list = desktop.list(self.head).expect("connected head");
        let selected = desktop.active(self.head);
        let active = list
            .iter()
            .position(|&id| Some(id) == selected)
            .expect("active workspace");
        let capacity = Grid::tag_rows(area);
        let rows = if self.kind == Some(Kind::Share) {
            capacity
        } else {
            0
        };
        // A cramped head can trade a column for additional ordinal digits.
        // Keep the width stable across pages, including the short last page.
        let mut max_number = list.len();
        if rows != 0 && area.size.width() < (2 * (WIDTH + MARGIN) + GAP) as u32 {
            for &id in list {
                max_number = max_number.max(desktop.subscriptions(id).count());
            }
        }
        let mut bytes = [0; 64];
        let minimum = if max_number < 10 {
            36
        } else {
            let widest = format(&mut bytes, format_args!("#{max_number} "));
            self.width(widest, "").clamp(36, WIDTH)
        };
        let Some(grid) = Grid::new(area, active, minimum, capacity) else {
            return Ok(());
        };
        let mut band = 0;
        let mut group = 0;
        if matches!(self.kind, Some(Kind::Move | Kind::Share))
            && let Some(grab) = self.lab.scene.control().grab()
        {
            let request = self.lab.page(self.head, grab);
            let pages;
            (group, band, pages) = grid.page(desktop, list, request, rows);
            targets.shelf = Some(Shelf {
                grab,
                page: request.min(pages - 1),
                pages,
                pager: None,
            });
        }
        let mut column = 0;
        let mut detail = None;
        let mut bottom = grid.margin;
        let inline = area.size.height() < (grid.margin + 3 * HEIGHT + 2 * GAP) as u32
            && targets.shelf.is_some_and(|s| s.pages > 1);
        for (i, &id) in list.iter().enumerate() {
            let current = i == active;
            if targets.shelf.is_some() && !(grid.columns > 1 && current || grid.group(i) == group) {
                continue;
            }
            let urgent = desktop.members(id).any(|window| self.lab.urgent(window));
            if targets.shelf.is_none()
                && !current
                && (!urgent || column + 1 == grid.columns && i < active)
            {
                continue;
            }
            let color = if urgent {
                URGENT
            } else if current {
                ACTIVE
            } else {
                IDLE
            };
            let mark = if urgent { "!" } else { "" };
            let selected = if current { "*" } else { "" };
            let more = if inline { ">" } else { "" };
            let number = format(&mut bytes, format_args!("{mark}{selected}{}{more} ", i + 1));
            let name = desktop.name(id).unwrap_or_else(|| {
                if desktop.members(id).next().is_none() {
                    "+ Empty"
                } else {
                    ""
                }
            });
            let x = area.origin.x + grid.margin + column as i32 * (grid.width + GAP);
            let mut bounds = badge(x, area.origin.y + grid.margin, grid.width);
            if self.destination(targets, id, bounds, color, number, Caption::Workspace(name))? {
                detail = Some(name);
            }
            bottom = bottom.max(grid.margin + HEIGHT);
            let visible = if current && targets.shelf.is_none() {
                capacity.min(1)
            } else {
                rows
            };
            for (n, (tag, _)) in desktop
                .subscriptions(id)
                .enumerate()
                .skip(band * rows)
                .take(visible)
            {
                bounds.origin.y += HEIGHT + GAP;
                let prefix = format(&mut bytes, format_args!("#{} ", n + 1));
                if self.destination(targets, id, bounds, VIEW, prefix, Caption::Tag(tag))? {
                    detail = Some(tag);
                }
                bottom = bottom.max(bounds.origin.y - area.origin.y + HEIGHT);
            }
            column += 1;
            if column == grid.columns {
                break;
            }
        }
        let Some(shelf) = &mut targets.shelf else {
            let right = grid.margin + column as i32 * (grid.width + GAP) - GAP;
            self.idle = Size::new(right as u32, bottom as u32).map(|size| Rect {
                origin: area.origin,
                size,
            });
            return Ok(());
        };
        let y = area.origin.y + bottom + GAP;
        let mut x = area.origin.x + grid.margin;
        if i64::from(y + HEIGHT) > area.bottom() {
            return Ok(());
        }
        if shelf.pages > 1 {
            let hint = if grid.width >= WIDTH { "Wheel " } else { "" };
            let label = format(
                &mut bytes,
                format_args!("{hint}{}/{}", shelf.page + 1, shelf.pages),
            );
            let width = self.width("", label).min(grid.width);
            let rect = badge(x, y, width);
            self.label(rect, IDLE, "", label)?;
            shelf.pager = Some(rect);
            targets.obstructions.push(rect);
            x += width + GAP;
        }
        if let Some(text) = detail {
            let width = self
                .width("", text)
                .min((area.right() - i64::from(x + grid.margin)) as i32);
            if width > grid.width {
                let rect = badge(x, y, width);
                self.label(rect, ACTIVE, "", text)?;
                targets.obstructions.push(rect);
            }
        }
        Ok(())
    }

    fn destination(
        &mut self,
        targets: &mut Targets,
        id: WorkspaceId,
        bounds: Rect,
        mut accent: u32,
        prefix: &str,
        caption: Caption<'_>,
    ) -> io::Result<bool> {
        let pixels = self.pixels(bounds);
        let text = caption.text();
        let tag = matches!(caption, Caption::Tag(_)).then_some(text);
        let room = pixels.x2 - pixels.x1 - 2 * self.spec.scale.edge(6) as i32;
        let cell = self.font.width("1");
        let Some(prefix) = compact(prefix, caption, room / cell, self.font.width(text) / cell)
        else {
            return Ok(false);
        };
        if pixels.y2 - pixels.y1 < self.font.height() {
            return Ok(false);
        }
        let mut expand = false;
        if targets.shelf.is_some() {
            let Some(item) = Indicator::new(&self.lab.scene, self.head, id, bounds, tag) else {
                return Ok(false);
            };
            if bounds.contains(self.pointer) {
                expand = self.width(prefix, text) > bounds.size.width() as i32;
                if let Some(preview) = self.preview
                    && self
                        .lab
                        .displayed_targets(self.head)
                        .is_some_and(|old| old.indicators.iter().any(|(_, i)| i == &item))
                {
                    accent = if preview.valid && preview.guides.contains(&Some(bounds)) {
                        VALID
                    } else {
                        INVALID
                    };
                }
            }
            targets.indicators.push((bounds, item));
        } else if targets
            .obstructions
            .iter()
            .any(|r| r.intersection(bounds).is_some())
        {
            return Ok(false);
        }
        self.label(bounds, accent, prefix, text)?;
        if prefix.is_empty() {
            // A literal may itself look like a numbered label. Mark the
            // gutter, not a text cell, so the two can never look identical.
            let inset = self.spec.scale.edge(2) as i32;
            let mark = super::Box32 {
                x1: pixels.x2 - 2 * inset,
                x2: pixels.x2 - inset,
                y1: pixels.y1 + 2 * inset,
                y2: pixels.y2 - 2 * inset,
            };
            self.canvas.fill(
                super::Operation::Src,
                super::Color::from_u32(0xff000000 | VIEW),
                [mark],
            )?;
        }
        Ok(expand)
    }
}
