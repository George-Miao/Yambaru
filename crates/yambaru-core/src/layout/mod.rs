//! Each workspace keeps its layouts in parallel. Membership changes update
//! every order; suppression changes `visible` without removing a placement.
//! Solving never changes membership, remembered sizes or the inactive orders.

mod column;
mod plan;
mod resize;
mod solve;

use std::collections::BTreeMap;
use std::num::{NonZeroU32, NonZeroUsize};

pub use column::ColumnEdit;
pub use plan::{Direction, Layer, Plan, Slot, Tab, Target};
pub use resize::Resize;
pub use solve::CoordinateOverflow;

use crate::WindowId;
use crate::geometry::{Point, Rect, Size};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Scroll,
    Master,
    Grid,
    Monocle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Center {
    Always,

    #[default]
    Overflow,

    Never,
}

/// A proper fraction. Integer division leaves any odd unit to the trailing
/// side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ratio {
    numerator: u32,
    denominator: u32,
}

impl Ratio {
    pub fn new(numerator: u32, denominator: u32) -> Option<Self> {
        (0 < numerator && numerator < denominator).then_some(Self {
            numerator,
            denominator,
        })
    }

    fn of(self, length: u32) -> u32 {
        (u64::from(length) * u64::from(self.numerator) / u64::from(self.denominator)) as u32
    }
}

impl Default for Ratio {
    fn default() -> Self {
        Self {
            numerator: 1,
            denominator: 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    Logical(NonZeroU32),
    Fraction(Ratio),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Insets {
    pub left: u32,
    pub right: u32,
    pub top: u32,
    pub bottom: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gaps {
    pub inner: u32,
    pub outer: u32,

    /// Override the outer gap for one tiled window, independently of floats.
    pub single: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    min: Size,
    max: Size,
}

impl Limits {
    pub fn new(min: Size, max: Size) -> Option<Self> {
        (min.width() <= max.width() && min.height() <= max.height()).then_some(Self { min, max })
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            min: Size::new(1, 1).unwrap(),
            max: Size::new(i32::MAX as u32, i32::MAX as u32).unwrap(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub limits: Limits,
    pub visible: bool,

    /// Remember the requested offset from the work area's top left, not its
    /// clamped projection on a particular monitor. None restores the tile.
    floating: Option<Rect>,
}

impl Placement {
    pub fn float_bounds(&self) -> Option<Rect> {
        self.floating
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expansion {
    Maximized,
    Fullscreen,
}

#[derive(Clone, Copy, Debug)]
struct Preset {
    width: Width,
    fit: bool,
}

impl Default for Preset {
    fn default() -> Self {
        Self {
            width: Width::Fraction(Ratio::default()),
            fit: false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum UnderPin {
    Tile,
    Float,
}

#[derive(Debug)]
struct Tile {
    placement: Placement,
    // Replay the same client snapshot when validating and previewing grips.
    mapped: bool,
    // Work-relative request while tiled. Removing the placement retires it.
    last_float: Option<Rect>,
    preset: Preset,
    pinned_from: Option<UnderPin>,
    simulated_fullscreen: bool,
}

impl Tile {
    fn float_request(&self, work: Rect, committed: Size) -> Rect {
        self.placement
            .floating
            .or(self.last_float)
            .unwrap_or_else(|| {
                let cap = Ratio::new(3, 4).unwrap();
                let size = self.placement.limits.constrain(
                    committed.width().min(cap.of(work.size.width())),
                    committed.height().min(cap.of(work.size.height())),
                );
                Rect {
                    origin: Point {
                        x: (work.size.width().saturating_sub(size.width()) / 2) as i32,
                        y: (work.size.height().saturating_sub(size.height()) / 2) as i32,
                    },
                    size,
                }
            })
    }
}

#[derive(Debug)]
struct Column {
    rows: Vec<WindowId>,
    preset: Preset,
    // One requested share. The other visible rows divide the remainder.
    height: Option<(WindowId, Ratio)>,
    // None splits the column. Suppression leaves the preferred tab intact.
    tab: Option<WindowId>,
}

impl Column {
    fn new(window: WindowId, preset: Preset) -> Self {
        Self {
            rows: vec![window],
            preset,
            height: None,
            tab: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Reveal {
    window: WindowId,
    // After unstacking, show the old group too if both columns fit.
    left: Option<WindowId>,
}

#[derive(Debug, Default)]
struct Strip {
    columns: Vec<Column>,
    focus: Option<WindowId>,

    /// A surviving window and its column's leading edge relative to the view.
    anchor: Option<(WindowId, i64)>,

    /// Last solved viewport, independent of the anchor's identity. Only a
    /// drop may relocate that anchor *and* request a specific preview pan.
    offset: i64,

    pan: Option<i64>,

    /// Manual sizing may pin the opposite edge beyond ordinary centering.
    pinned: bool,

    /// Consume an edit's visibility request only on a successful solve.
    reveal: Option<Reveal>,
}

impl Strip {
    fn panned(&self, delta: i32) -> Option<i64> {
        if delta == 0 {
            self.pan
        } else {
            Some(self.pan.unwrap_or(0).saturating_add(delta.into()))
        }
    }

    fn expose(&mut self, window: WindowId, left: Option<WindowId>, delta: i32) {
        self.pan = Some(self.panned(delta).unwrap_or_default());
        self.reveal = Some(Reveal { window, left });
    }

    fn column(&self, id: WindowId) -> Option<usize> {
        self.columns.iter().position(|c| c.rows.contains(&id))
    }

    fn select_tab(&mut self, window: WindowId) {
        if let Some(column) = self
            .columns
            .iter_mut()
            .find(|column| column.tab.is_some() && column.rows.contains(&window))
        {
            column.tab = Some(window);
        }
    }

    fn detach(&mut self, index: usize, id: WindowId) {
        let column = &mut self.columns[index];
        let position = column.rows.iter().position(|&row| row == id).unwrap();
        column.rows.remove(position);
        if column.rows.len() < 2 {
            column.tab = None;
        } else if column.tab == Some(id) {
            column.tab = column.rows.get(position).or(column.rows.last()).copied();
        }
        if column.height.is_some_and(|(row, _)| row == id) {
            column.height = None;
        }
        if column.rows.is_empty() {
            self.columns.remove(index);
        }
    }

    fn place(&mut self, id: WindowId, preset: Preset, target: Target, after: usize) {
        let source = self.column(id).unwrap();
        let split = matches!(target.direction, Direction::Left | Direction::Right);
        let rows = &mut self.columns[source].rows;
        if !split && rows.contains(&target.window) {
            // Reordering within a group keeps its row preference.
            reorder(rows, id, target.window, after);
            return;
        }

        self.detach(source, id);
        let index = self.column(target.window).unwrap();
        if split {
            self.columns.insert(index + after, Column::new(id, preset));
        } else {
            let rows = &mut self.columns[index].rows;
            let index = rows.iter().position(|&w| w == target.window).unwrap();
            rows.insert(index + after, id);
        }
    }
}

/// Each non-scrolling layout groups its flat order at solve time. Its
/// insertion point survives independently of the visible grouping.
#[derive(Debug, Default)]
struct Order {
    windows: Vec<WindowId>,
    focus: Option<WindowId>,
}

fn reorder(windows: &mut [WindowId], id: WindowId, target: WindowId, after: usize) {
    let from = windows.iter().position(|&w| w == id).unwrap();
    let boundary = windows.iter().position(|&w| w == target).unwrap() + after;
    if from < boundary {
        windows[from..boundary].rotate_left(1);
    } else {
        windows[boundary..=from].rotate_right(1);
    }
}

impl Order {
    fn index(&self, id: WindowId) -> Option<usize> {
        self.windows.iter().position(|&w| w == id)
    }

    fn insert(&mut self, id: WindowId) {
        let index = self
            .focus
            .and_then(|w| self.index(w))
            .map_or(self.windows.len(), |i| i + 1);
        self.windows.insert(index, id);
    }

    fn remove(&mut self, id: WindowId) {
        let index = self.index(id).unwrap();
        self.windows.remove(index);
        if self.focus == Some(id) {
            self.focus = self.windows.get(index).or(self.windows.last()).copied();
        }
    }

    fn place(&mut self, id: WindowId, target: WindowId, after: usize) {
        reorder(&mut self.windows, id, target, after);
    }

    fn swap(&mut self, a: WindowId, b: WindowId) -> bool {
        let (Some(a), Some(b)) = (self.index(a), self.index(b)) else {
            return false;
        };
        self.windows.swap(a, b);
        true
    }
}

#[derive(Debug)]
pub struct Layout {
    mode: Mode,
    pub reserved: Insets,
    pub gaps: Gaps,
    pub center: Center,
    pub center_lone: bool,
    pub masters: NonZeroUsize,
    pub ratio: Ratio,
    tiles: BTreeMap<WindowId, Tile>,
    strip: Strip,
    master: Order,
    grid: Order,
    monocle: Order,
    before_grid: Mode,
    before_monocle: Mode,
    raised: Option<WindowId>,
    // Back to front, independent of which ordinary float was last raised.
    pins: Vec<WindowId>,
    // Project a summoned window last without editing its ordinary tile,
    // float, pin, expansion or any stored layout order.
    pub(crate) scratchpad: Option<(WindowId, Rect)>,
    expansion: Option<(WindowId, Expansion)>,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            mode: Mode::Scroll,
            reserved: Insets::default(),
            gaps: Gaps::default(),
            center: Center::default(),
            center_lone: false,
            masters: NonZeroUsize::MIN,
            ratio: Ratio::default(),
            tiles: BTreeMap::new(),
            strip: Strip::default(),
            master: Order::default(),
            grid: Order::default(),
            monocle: Order::default(),
            before_grid: Mode::Scroll,
            before_monocle: Mode::Scroll,
            raised: None,
            pins: Vec::new(),
            scratchpad: None,
            expansion: None,
        }
    }
}

impl Layout {
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Keep the primary layout when visiting grid, and the entire grid
    /// return path when visiting monocle from there.
    pub fn set_mode(&mut self, mode: Mode) {
        if self.mode == mode {
            return;
        }
        if matches!(self.mode, Mode::Scroll | Mode::Master) {
            self.before_grid = self.mode;
        }
        if mode == Mode::Monocle {
            self.before_monocle = self.mode;
            let active = match self.mode {
                Mode::Scroll => self.strip.focus,
                Mode::Master => self.master.focus,
                Mode::Grid => self.grid.focus,
                Mode::Monocle => unreachable!(),
            };
            if let Some(id) = active.filter(|&id| self.tiled(id)) {
                self.monocle.focus = Some(id);
            }
        }
        self.mode = mode;
    }

    /// Asking for the current mode again returns to its predecessor.
    /// Scrolling columns and master-stack toggle directly between each other.
    pub fn toggle_mode(&mut self, mode: Mode) {
        self.set_mode(if self.mode != mode {
            mode
        } else {
            match mode {
                Mode::Scroll => Mode::Master,
                Mode::Master => Mode::Scroll,
                Mode::Grid => self.before_grid,
                Mode::Monocle => self.before_monocle,
            }
        });
    }

    /// Insert once beside each layout's own focus, or append if none is set.
    pub fn insert(&mut self, id: WindowId, limits: Limits) -> bool {
        let std::collections::btree_map::Entry::Vacant(entry) = self.tiles.entry(id) else {
            return false;
        };
        let preset = Preset::default();
        entry.insert(Tile {
            mapped: true,
            placement: Placement {
                limits,
                visible: true,
                floating: None,
            },
            last_float: None,
            preset,
            pinned_from: None,
            simulated_fullscreen: false,
        });
        let index = self
            .strip
            .focus
            .and_then(|focus| self.strip.column(focus))
            .map_or(self.strip.columns.len(), |i| i + 1);
        self.strip.columns.insert(index, Column::new(id, preset));
        self.master.insert(id);
        self.grid.insert(id);
        self.monocle.insert(id);
        true
    }

    fn summoned(&self, id: WindowId) -> bool {
        self.scratchpad.is_some_and(|(window, _)| window == id)
    }

    fn tiled(&self, id: WindowId) -> bool {
        let p = &self.tiles[&id].placement;
        p.visible && p.floating.is_none() && !self.summoned(id)
    }

    /// Prefer the same column, then the next visible column, then the previous.
    fn successor(&self, index: usize, tiled: impl Fn(WindowId) -> bool) -> Option<WindowId> {
        let (before, after) = self.strip.columns.split_at(index);
        after
            .iter()
            .chain(before.iter().rev())
            .flat_map(|column| column.rows.iter().copied())
            .find(|&id| tiled(id))
    }

    /// Retire missing placements through the same succession rules as a close.
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(WindowId) -> bool) {
        let removed: Vec<_> = self.tiles.keys().copied().filter(|&id| !keep(id)).collect();
        for id in removed {
            self.remove(id);
        }
    }

    pub fn remove(&mut self, id: WindowId) -> bool {
        let Some(tile) = self.tiles.remove(&id) else {
            return false;
        };
        if self.summoned(id) {
            self.scratchpad = None;
        }
        if tile.pinned_from.is_some() {
            self.pins.retain(|&pin| pin != id);
        }
        let index = self
            .strip
            .column(id)
            .expect("every placement belongs to a column");
        self.strip.detach(index, id);
        if self.strip.columns.is_empty() {
            self.strip.pan = None;
            self.strip.offset = 0;
            self.strip.pinned = false;
        }
        if let Some(reveal) = &mut self.strip.reveal {
            if reveal.window == id {
                self.strip.reveal = None;
            } else if reveal.left == Some(id) {
                reveal.left = None;
            }
        }
        if self.raised == Some(id) {
            self.raised = None;
        }
        let focused = self.strip.focus == Some(id);
        let anchored = self.strip.anchor.filter(|&(anchor, _)| anchor == id);
        if focused || anchored.is_some() {
            let successor = self.successor(index, |id| self.tiled(id));
            if focused {
                self.strip.focus = successor;
            }
            if let Some((_, x)) = anchored {
                self.strip.anchor = successor.map(|w| (w, x));
            }
        }
        self.master.remove(id);
        self.grid.remove(id);
        self.monocle.remove(id);
        if self.expansion.is_some_and(|(w, _)| w == id) {
            self.expansion = None;
        }
        true
    }

    pub(crate) fn set_client(&mut self, id: WindowId, limits: Limits, mapped: bool) {
        let tile = self.tiles.get_mut(&id).expect("member has a slot");
        tile.placement.limits = limits;
        tile.mapped = mapped;
    }

    pub fn placement_mut(&mut self, id: WindowId) -> Option<&mut Placement> {
        Some(&mut self.tiles.get_mut(&id)?.placement)
    }

    /// Focus a tile in the active layout, ending manual panning. Raising a
    /// float keeps the current view and tiled insertion point untouched.
    pub fn focus(&mut self, id: WindowId) -> bool {
        let Some(tile) = self.tiles.get(&id).filter(|t| t.placement.visible) else {
            return false;
        };
        if self.summoned(id) {
            return true;
        }
        if tile.pinned_from.is_some() {
            if self.pins.last() != Some(&id) {
                let index = self.pins.iter().position(|&pin| pin == id).unwrap();
                self.pins[index..].rotate_left(1);
            }
            return true;
        }
        if tile.placement.floating.is_some() {
            self.raised = Some(id);
            return true;
        }
        match self.mode {
            Mode::Scroll => {
                self.strip.select_tab(id);
                self.strip.focus = Some(id);
                self.strip.pan = None;
                self.strip.pinned = false;
                self.strip.reveal = None;
            }
            Mode::Master => self.master.focus = Some(id),
            Mode::Grid => self.grid.focus = Some(id),
            Mode::Monocle => self.monocle.focus = Some(id),
        }
        true
    }

    pub fn placement(&self, id: WindowId) -> Option<&Placement> {
        self.tiles.get(&id).map(|tile| &tile.placement)
    }

    /// Work area for output-relative floating requests. A fully reserved or
    /// unrepresentable origin offers no placement.
    pub fn work(&self, output: Rect) -> Option<Rect> {
        self.reserved.apply(output).ok()?
    }

    pub fn always_on_top(&self, id: WindowId) -> bool {
        self.tiles
            .get(&id)
            .is_some_and(|tile| tile.pinned_from.is_some())
    }

    /// Validate the layer on a drag receipt, including an expanded window
    /// serving as the background for a pin. No geometry solve is needed.
    pub(crate) fn layer(&self, id: WindowId) -> Option<Layer> {
        let tile = self.tiles.get(&id).filter(|t| t.placement.visible)?;
        if self.summoned(id) || tile.pinned_from.is_some() {
            return Some(Layer::Float);
        }
        if let Some((resident, kind)) = self.active_expansion() {
            return (resident == id).then_some(match kind {
                Expansion::Maximized => Layer::Maximized,
                Expansion::Fullscreen => Layer::Fullscreen,
            });
        }
        Some(if tile.placement.floating.is_some() {
            Layer::Float
        } else {
            Layer::Tile
        })
    }

    /// Pins can leave their layer even while a different window is
    /// fullscreen. Returning to an ordinary layer may then hide this window.
    fn can_change_layer(&self, id: WindowId) -> bool {
        !self.summoned(id) && matches!(self.layer(id), Some(Layer::Tile | Layer::Float))
    }

    fn unpin(&mut self, id: WindowId) {
        if self
            .tiles
            .get_mut(&id)
            .unwrap()
            .pinned_from
            .take()
            .is_some()
        {
            self.pins.retain(|&pin| pin != id);
        }
    }

    /// Pin the existing float or lift this tile without detaching it.
    /// Preserve the original layer across resizes, suppression and reload.
    pub fn toggle_always_on_top(&mut self, id: WindowId, output: Rect, committed: Size) -> bool {
        if !self.can_change_layer(id) {
            return false;
        }
        let tile = &self.tiles[&id];
        match tile.pinned_from {
            Some(UnderPin::Tile) => return self.toggle_floating(id, output, committed),
            Some(UnderPin::Float) => {
                self.unpin(id);
                return self.focus(id);
            }
            None => {}
        }
        let origin = if tile.placement.floating.is_some() {
            UnderPin::Float
        } else if self.toggle_floating(id, output, committed) {
            UnderPin::Tile
        } else {
            return false;
        };
        if self.raised == Some(id) {
            self.raised = None;
        }
        self.tiles.get_mut(&id).unwrap().pinned_from = Some(origin);
        self.pins.push(id);
        true
    }

    /// An explicit return to tiling also leaves the pinned layer.
    pub fn set_float_bounds(&mut self, id: WindowId, bounds: Option<Rect>) -> bool {
        let Some(tile) = self.tiles.get_mut(&id) else {
            return false;
        };
        tile.placement.floating = bounds;
        if bounds.is_none() {
            self.unpin(id);
        }
        true
    }

    pub(crate) fn float_request(
        &self,
        id: WindowId,
        output: Rect,
        committed: Size,
    ) -> Option<Rect> {
        Some(
            self.tiles
                .get(&id)?
                .float_request(self.work(output)?, committed),
        )
    }

    /// Toggle the focused placement without removing it from any tiled
    /// order. The first float leaves room around the committed client size.
    /// Later toggles restore the request, not a particular display's clip.
    pub fn toggle_floating(&mut self, id: WindowId, output: Rect, committed: Size) -> bool {
        if !self.can_change_layer(id) {
            return false;
        }
        let Some(work) = self.work(output) else {
            return false;
        };
        let tile = self.tiles.get_mut(&id).unwrap();
        if let Some(rect) = tile.placement.floating.take() {
            tile.last_float = Some(rect);
            self.unpin(id);
        } else {
            tile.placement.floating = Some(tile.float_request(work, committed));
            tile.last_float = None;
        }
        self.focus(id)
    }

    /// Positive logical deltas reveal the right side of the strip.
    pub fn pan(&mut self, delta: i32) {
        if self.mode == Mode::Scroll {
            self.strip.pan = self.strip.panned(delta);
        }
    }

    /// After a move, expose the destination tile. In a strip retain the
    /// displayed pan and move only as far as needed to show its column.
    pub fn reveal(&mut self, window: WindowId, delta: i32) {
        if !self.tiles.contains_key(&window) || !self.tiled(window) {
            return;
        }
        match self.mode {
            Mode::Scroll => {
                self.strip.select_tab(window);
                self.strip.expose(window, None, delta);
            }
            Mode::Monocle => self.monocle.focus = Some(window),
            Mode::Master | Mode::Grid => {}
        }
    }

    /// Resize the group and remember the preset for this member on expulsion.
    pub fn set_width(&mut self, id: WindowId, width: Width) -> bool {
        let Some(index) = self.strip.column(id) else {
            return false;
        };
        self.resize_column(index, id, width);
        true
    }

    pub fn toggle_fit(&mut self, id: WindowId) -> bool {
        let Some(index) = self.strip.column(id) else {
            return false;
        };
        self.fit_column(index, id);
        true
    }

    /// Only real expansion changes geometry, excludes neighbors or covers
    /// panels. It survives suppression but not removal of the placement.
    pub fn expansion(&self) -> Option<(WindowId, Expansion)> {
        self.expansion
    }

    /// The saved expansion is suspended while its owner is stashed or
    /// summoned. A different resident may still cover ordinary windows.
    pub fn active_expansion(&self) -> Option<(WindowId, Expansion)> {
        self.expansion
            .filter(|&(window, _)| self.tiles[&window].placement.visible && !self.summoned(window))
    }

    pub fn expand(&mut self, request: Option<(WindowId, Expansion)>) -> bool {
        if let Some((window, _)) = request {
            if self.summoned(window) {
                return false;
            }
            let Some(tile) = self.tiles.get_mut(&window) else {
                return false;
            };
            if tile.pinned_from.is_some() {
                return false;
            }
            tile.simulated_fullscreen = false;
        }
        self.expansion = request;
        true
    }

    pub fn simulated_fullscreen(&self, id: WindowId) -> bool {
        self.tiles
            .get(&id)
            .is_some_and(|tile| tile.simulated_fullscreen)
    }

    /// Keep the client's fullscreen state inside its normal placement. A
    /// simulation can replace this tile's expansion but not a neighbor's.
    pub fn set_simulated_fullscreen(&mut self, id: WindowId, enabled: bool) -> bool {
        if self.summoned(id) {
            return false;
        }
        let Some(tile) = self.tiles.get_mut(&id) else {
            return false;
        };
        if enabled && self.expansion.is_some_and(|(window, _)| window == id) {
            self.expansion = None;
        }
        tile.simulated_fullscreen = enabled;
        true
    }

    /// State to advertise while this placement controls its client. Never
    /// use this answer to determine display coverage.
    pub fn client_expansion(&self, id: WindowId) -> Option<Expansion> {
        if self.summoned(id) {
            None
        } else if self.simulated_fullscreen(id) {
            Some(Expansion::Fullscreen)
        } else {
            self.expansion
                .and_then(|(window, kind)| (window == id).then_some(kind))
        }
    }

    /// Move a placement without changing its home or other layout orders.
    /// Only the strip distinguishes new columns from vertical splits.
    pub fn place(&mut self, id: WindowId, target: Target) -> bool {
        let Some(tile) = self.tiles.get(&id) else {
            return false;
        };
        if id == target.window || !self.tiles.contains_key(&target.window) {
            return false;
        }
        let after = usize::from(matches!(
            target.direction,
            Direction::Right | Direction::Down
        ));
        match self.mode {
            Mode::Scroll => self.strip.place(id, tile.preset, target, after),
            Mode::Master => self.master.place(id, target.window, after),
            Mode::Grid => self.grid.place(id, target.window, after),
            Mode::Monocle => self.monocle.place(id, target.window, after),
        }
        true
    }

    /// Exchange whole columns in the strip or individual entries otherwise.
    pub fn swap_groups(&mut self, a: WindowId, b: WindowId) -> bool {
        match self.mode {
            Mode::Scroll => {
                let (Some(a), Some(b)) = (self.strip.column(a), self.strip.column(b)) else {
                    return false;
                };
                self.strip.columns.swap(a, b);
                true
            }
            Mode::Master => self.master.swap(a, b),
            Mode::Grid => self.grid.swap(a, b),
            Mode::Monocle => self.monocle.swap(a, b),
        }
    }
}

#[cfg(test)]
mod tests;
