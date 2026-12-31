//! Each workspace keeps its layouts in parallel. Membership changes update
//! every order; suppression changes `visible` without removing a placement.
//! Solving never changes membership, remembered sizes or the inactive orders.

mod axis;
mod column;
mod master;
mod plan;
mod replacement;
mod resize;
mod solve;
mod split;

use std::collections::BTreeMap;
use std::num::{NonZeroU32, NonZeroUsize};

pub use column::ColumnEdit;
pub use master::MasterEdit;
pub use plan::{Direction, Layer, Plan, Slot, Tab, Target};
use replacement::Pair;
pub use resize::Resize;
pub(crate) use resize::ResizePress;
pub use solve::CoordinateOverflow;
pub use split::SplitEdit;

use crate::WindowId;
use crate::geometry::{Point, Rect, Size};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Scroll,
    Vertical,
    Master,
    Deck,
    Grid,
    Split,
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

// A standalone layout fills its assigned slots. Surface-backed layouts
// also have to fit the actual buffer, which can lag behind a configure.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Mapping {
    Direct,
    Surface(Option<Rect>),
}

impl Mapping {
    fn live(self) -> bool {
        !matches!(self, Self::Surface(None))
    }

    pub(crate) fn fits(self, rect: Rect, clip: Rect) -> bool {
        match self {
            Self::Direct => true,
            Self::Surface(None) => false,
            Self::Surface(Some(geometry)) => {
                rect == clip || crate::presented::Fit::new(geometry, rect, clip).is_some()
            }
        }
    }
}

#[derive(Debug)]
struct Tile {
    placement: Placement,
    pair: Option<Pair>,
    inherited_float: bool,
    // Replay the same client snapshot when validating and previewing grips.
    mapping: Mapping,
    // Work-relative request while tiled. Removing the placement retires it.
    last_float: Option<Rect>,
    // Restored on expulsion, independently of the enclosing group's size.
    presets: [Preset; 2],
    pinned_from: Option<UnderPin>,
    simulated_fullscreen: bool,
}

impl Tile {
    fn new(limits: Limits) -> Self {
        Self {
            placement: Placement {
                limits,
                visible: true,
                floating: None,
            },
            pair: None,
            inherited_float: false,
            mapping: Mapping::Direct,
            last_float: None,
            presets: [Preset::default(); 2],
            pinned_from: None,
            simulated_fullscreen: false,
        }
    }

    fn tiled(&self) -> bool {
        self.placement.visible && self.placement.floating.is_none()
    }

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
    grouping: u64,
    preset: Preset,
    // One requested share. The other visible rows divide the remainder.
    height: Option<(WindowId, Ratio)>,
    // Keep the active row even in a split so an endpoint jump can return
    // to it. Suppression leaves the preferred tab intact.
    selected: WindowId,
    tabbed: bool,
}

impl Column {
    fn new(window: WindowId, preset: Preset, grouping: u64) -> Self {
        Self {
            rows: vec![window],
            grouping,
            preset,
            height: None,
            selected: window,
            tabbed: false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Reveal {
    // After unstacking, show the old group too if both columns fit.
    Move {
        window: WindowId,
        beside: Option<WindowId>,
    },
    // Preserve the viewport whenever the incoming client can already paint.
    Handoff(WindowId),
}

#[derive(Debug, Default)]
struct Strip {
    columns: Vec<Column>,
    // Independent of placement lifetimes: regrouping only retires edge
    // requests for the columns whose membership changed.
    next_grouping: u64,
    // The viewport can still be centered on A when a restored layout
    // keeps B as its visible keyboard owner. Open the next tile after B.
    focus: Option<WindowId>,
    insert_after: Option<WindowId>,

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

    fn expose(&mut self, window: WindowId, beside: Option<WindowId>, delta: i32) {
        self.pan = Some(self.panned(delta).unwrap_or_default());
        self.reveal = Some(Reveal::Move { window, beside });
    }

    fn column(&self, id: WindowId) -> Option<usize> {
        self.columns.iter().position(|c| c.rows.contains(&id))
    }

    fn focus(&mut self, id: WindowId) {
        self.focus = Some(id);
        self.insert_after = Some(id);
    }

    fn insert(&mut self, id: WindowId, preset: Preset) {
        let index = self
            .insert_after
            .and_then(|focus| self.column(focus))
            .map_or(self.columns.len(), |i| i + 1);
        self.add_column(index, id, preset);
    }

    fn add_column(&mut self, index: usize, id: WindowId, preset: Preset) {
        self.next_grouping += 1;
        self.columns
            .insert(index, Column::new(id, preset, self.next_grouping));
    }

    /// Prefer the same column, then the next visible column, then the previous.
    fn successor(&self, index: usize, tiled: impl Fn(WindowId) -> bool) -> Option<WindowId> {
        let (before, after) = self.columns.split_at(index);
        after
            .iter()
            .chain(before.iter().rev())
            .flat_map(|column| column.rows.iter().copied())
            .find(|&id| tiled(id))
    }

    fn remove(
        &mut self,
        id: WindowId,
        tiles: &BTreeMap<WindowId, Tile>,
        summoned: Option<WindowId>,
    ) {
        let index = self
            .column(id)
            .expect("every placement belongs to a column");
        self.detach(index, id, tiles);
        if self.columns.is_empty() {
            *self = Self::default();
            return;
        }
        match &mut self.reveal {
            Some(Reveal::Move { window, .. } | Reveal::Handoff(window)) if *window == id => {
                self.reveal = None;
            }
            Some(Reveal::Move { beside, .. }) if *beside == Some(id) => *beside = None,
            _ => {}
        }
        let focused = self.focus == Some(id);
        let insertion = self.insert_after == Some(id);
        let anchored = self.anchor.filter(|&(anchor, _)| anchor == id);
        if focused || insertion || anchored.is_some() {
            let successor = self.successor(index, |w| tiles[&w].tiled() && Some(w) != summoned);
            if focused {
                self.focus = successor;
            }
            if insertion {
                self.insert_after = successor;
            }
            if let Some((_, x)) = anchored {
                self.anchor = successor.map(|w| (w, x));
            }
        }
    }

    fn select(&mut self, window: WindowId) {
        let index = self.column(window).expect("every tile belongs to a column");
        self.columns[index].selected = window;
    }

    fn detach(&mut self, index: usize, id: WindowId, tiles: &BTreeMap<WindowId, Tile>) {
        let column = &mut self.columns[index];
        let position = column.rows.iter().position(|&row| row == id).unwrap();
        column.rows.remove(position);
        if column.rows.is_empty() {
            self.columns.remove(index);
            return;
        }
        self.next_grouping += 1;
        column.grouping = self.next_grouping;
        if column.tabbed {
            // A dormant terminal and its viewer occupy one tab. Ordinary
            // suppressed siblings, unlike a replacement, can return together.
            column.tabbed = match column.rows.as_slice() {
                [_] => false,
                [a, b] => tiles[a].terminal() != Some(*b) && tiles[b].terminal() != Some(*a),
                _ => true,
            };
        }
        if column.selected == id {
            column.selected = column.rows[position.min(column.rows.len() - 1)];
        }
        if column.height.is_some_and(|(row, _)| row == id) {
            column.height = None;
        }
    }

    fn place(
        &mut self,
        id: WindowId,
        preset: Preset,
        target: Target,
        tiles: &BTreeMap<WindowId, Tile>,
    ) {
        let source = self.column(id).unwrap();
        let split = matches!(target.direction, Direction::Left | Direction::Right);
        let rows = &mut self.columns[source].rows;
        if !split && rows.contains(&target.window) {
            // Reordering within a group keeps its row preference.
            reorder(rows, id, target, tiles);
            return;
        }

        if let Some(terminal) = tiles[&id].terminal() {
            self.columns[source].transfer_row(id, terminal);
        }
        self.detach(source, id, tiles);
        let index = self.column(target.window).unwrap();
        if split {
            let after = usize::from(target.direction == Direction::Right);
            self.add_column(index + after, id, preset);
        } else {
            self.next_grouping += 1;
            self.columns[index].grouping = self.next_grouping;
            let rows = &mut self.columns[index].rows;
            rows.insert(drop_index(rows, target, tiles), id);
        }
    }
}

/// Flat layouts group their order at solve time. Each insertion point
/// survives independently of the visible grouping.
#[derive(Debug, Default)]
struct Order {
    windows: Vec<WindowId>,
    focus: Option<WindowId>,
}

fn drop_index(windows: &[WindowId], target: Target, tiles: &BTreeMap<WindowId, Tile>) -> usize {
    let index = windows.iter().position(|&w| w == target.window).unwrap();
    if matches!(target.direction, Direction::Right | Direction::Down) {
        return index + 1;
    }
    slot_start(windows, index, tiles)
}

// Do not split a borrowed slot. Once the viewer moves away the two
// placements are independent in this order, not necessarily the others.
fn slot_start(windows: &[WindowId], index: usize, tiles: &BTreeMap<WindowId, Tile>) -> usize {
    if index > 0 && tiles[&windows[index]].terminal() == Some(windows[index - 1]) {
        return index - 1;
    }
    index
}

fn reorder(
    windows: &mut [WindowId],
    id: WindowId,
    target: Target,
    tiles: &BTreeMap<WindowId, Tile>,
) {
    let from = windows.iter().position(|&w| w == id).unwrap();
    let boundary = drop_index(windows, target, tiles);
    move_to(windows, from, boundary);
}

fn move_to(windows: &mut [WindowId], from: usize, boundary: usize) {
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

    fn swap(&mut self, a: WindowId, b: WindowId) -> bool {
        let (Some(a), Some(b)) = (self.index(a), self.index(b)) else {
            return false;
        };
        self.windows.swap(a, b);
        true
    }
}

#[derive(Debug, Default)]
struct MasterSplit {
    count: Option<NonZeroUsize>,
    ratio: Option<Ratio>,
    revision: u64,
}

#[derive(Debug, Default)]
struct Deck {
    order: Order,
    split: MasterSplit,
    // A master can own the keyboard without changing the displayed tab.
    selected: Option<WindowId>,
    // The selected tab may temporarily serve as a master. Its substitute
    // must also survive a late first buffer until the tab can return.
    substitute: Option<WindowId>,
    // A first map may replace the incumbent only if its next projection
    // contains pixels. Do not turn a failed proposal into saved focus.
    opening: Option<WindowId>,
}

#[derive(Debug)]
pub struct Layout {
    mode: Mode,
    pub reserved: Insets,
    pub gaps: Gaps,
    pub center: Center,
    pub center_lone: bool,

    /// Starting count for both master layouts until independently edited.
    pub masters: NonZeroUsize,

    /// Starting ratio for both master layouts until independently resized.
    pub ratio: Ratio,

    tiles: BTreeMap<WindowId, Tile>,
    // `strip` is vertical only in Vertical mode. Switching swaps the two
    // orders and their anchors without touching individual placements.
    strip: Strip,
    other_strip: Strip,
    master: Order,
    master_split: MasterSplit,
    deck: Deck,
    grid: Order,
    split: split::Tree,
    monocle: Order,
    history: Vec<Mode>,
    raised: Option<WindowId>,
    inherited_floats: Vec<replacement::FloatSlot>,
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
            other_strip: Strip::default(),
            master: Order::default(),
            master_split: MasterSplit::default(),
            deck: Deck::default(),
            grid: Order::default(),
            split: split::Tree::default(),
            monocle: Order::default(),
            history: Vec::new(),
            raised: None,
            inherited_floats: Vec::new(),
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

    pub(crate) fn partition_revision(&self) -> u64 {
        match self.mode {
            Mode::Split => self.split.revision,
            Mode::Master => self.master_split.revision,
            Mode::Deck => self.deck.split.revision,
            _ => 0,
        }
    }

    /// Remembered keyboard target, independently of the deck's selected tab.
    /// A caller transferring input must still check its presented owner.
    pub fn deck_focus(&self) -> Option<WindowId> {
        if self.mode == Mode::Deck {
            self.deck.order.focus
        } else {
            None
        }
    }

    /// Revisiting a layout unwinds nested toggles instead of creating a
    /// cycle. The history contains each prior mode at most once.
    pub fn set_mode(&mut self, mode: Mode) {
        if self.mode == mode {
            return;
        }
        if matches!(mode, Mode::Scroll | Mode::Master) {
            self.history.clear();
        } else if let Some(index) = self.history.iter().position(|&prior| prior == mode) {
            self.history.truncate(index);
        } else {
            self.history.push(self.mode);
        }
        self.deck.opening = None;
        let first_deck =
            mode == Mode::Deck && self.deck.order.focus.is_none() && self.deck.selected.is_none();
        if mode == Mode::Monocle || first_deck {
            let active = match self.mode {
                Mode::Scroll | Mode::Vertical => self.strip.focus,
                Mode::Master => self.master.focus,
                Mode::Deck => self.deck.order.focus,
                Mode::Grid => self.grid.focus,
                Mode::Split => self.split.focus,
                Mode::Monocle => self.monocle.focus,
            };
            if let Some(id) = active.filter(|&id| self.tiled(id)) {
                if mode == Mode::Deck {
                    self.deck.order.focus = Some(id);
                } else {
                    self.monocle.focus = Some(id);
                }
            }
        }
        if (mode == Mode::Vertical) != (self.mode == Mode::Vertical) {
            std::mem::swap(&mut self.strip, &mut self.other_strip);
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
                Mode::Deck | Mode::Grid | Mode::Monocle | Mode::Split | Mode::Vertical => *self
                    .history
                    .last()
                    .expect("secondary layout has a predecessor"),
            }
        });
    }

    /// Insert once beside each layout's own focus, or append if none is set.
    pub fn insert(&mut self, id: WindowId, limits: Limits) -> bool {
        let std::collections::btree_map::Entry::Vacant(entry) = self.tiles.entry(id) else {
            return false;
        };
        entry.insert(Tile::new(limits));
        self.strip.insert(id, Preset::default());
        self.other_strip.insert(id, Preset::default());
        self.master.insert(id);
        self.deck.order.insert(id);
        self.grid.insert(id);
        self.split
            .insert(id, |window| self.tiles[&window].terminal());
        self.monocle.insert(id);
        true
    }

    fn summoned(&self, id: WindowId) -> bool {
        self.scratchpad.is_some_and(|(window, _)| window == id)
    }

    fn tiled(&self, id: WindowId) -> bool {
        self.tiles[&id].tiled() && !self.summoned(id)
    }

    /// Retire missing placements through the same succession rules as a close.
    pub(crate) fn retain(
        &mut self,
        mut keep: impl FnMut(WindowId) -> bool,
        focused: impl Fn(WindowId) -> bool,
    ) {
        let removed: Vec<_> = self.tiles.keys().copied().filter(|&id| !keep(id)).collect();
        for id in removed {
            self.remove_member(id, &focused);
        }
    }

    pub fn remove(&mut self, id: WindowId) -> bool {
        let focused = self.strip.insert_after == Some(id);
        self.remove_member(id, |_| focused)
    }

    fn remove_member(&mut self, id: WindowId, focused: impl FnOnce(WindowId) -> bool) -> bool {
        let Some(tile) = self.tiles.remove(&id) else {
            return false;
        };
        self.release_float_slot(id, &tile);
        if let Some(pair) = tile.pair {
            self.release_pair(id, pair, focused);
        }
        if self.summoned(id) {
            self.scratchpad = None;
        }
        if tile.pinned_from.is_some() {
            self.pins.retain(|&pin| pin != id);
        }
        let summoned = self.scratchpad.map(|(window, _)| window);
        self.strip.remove(id, &self.tiles, summoned);
        self.other_strip.remove(id, &self.tiles, summoned);
        if self.raised == Some(id) {
            self.raised = None;
        }
        self.master.remove(id);
        self.deck.order.remove(id);
        if self.deck.opening == Some(id) {
            self.deck.opening = None;
        }
        if self.deck.selected == Some(id) {
            self.deck.selected = self.deck.substitute.take();
        } else if self.deck.substitute == Some(id) {
            self.deck.substitute = None;
        }
        self.grid.remove(id);
        self.split.remove(id);
        self.monocle.remove(id);
        if self.expansion.is_some_and(|(w, _)| w == id) {
            self.expansion = None;
        }
        true
    }

    pub(crate) fn set_client(&mut self, id: WindowId, limits: Limits, geometry: Option<Rect>) {
        let tile = self.tiles.get_mut(&id).expect("member has a slot");
        tile.placement.limits = limits;
        tile.mapping = Mapping::Surface(geometry);
    }

    pub(crate) fn mapping(&self, id: WindowId) -> Mapping {
        self.tiles[&id].mapping
    }

    pub fn placement_mut(&mut self, id: WindowId) -> Option<&mut Placement> {
        Some(&mut self.tiles.get_mut(&id)?.placement)
    }

    fn deck_master(&self, window: WindowId) -> bool {
        self.deck
            .order
            .windows
            .iter()
            .copied()
            .filter(|&id| self.tiled(id))
            .take(self.deck.split.count.unwrap_or(self.masters).get())
            .any(|id| id == window)
    }

    fn select_deck(&mut self, window: WindowId) {
        self.deck.opening = None;
        self.deck.order.focus = Some(window);
        if !self.deck_master(window) {
            self.deck.selected = Some(window);
            self.deck.substitute = None;
        }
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
            Mode::Scroll | Mode::Vertical => {
                self.strip.select(id);
                self.strip.focus(id);
                self.strip.pan = None;
                self.strip.pinned = false;
                self.strip.reveal = None;
            }
            Mode::Master => self.master.focus = Some(id),
            Mode::Deck => self.select_deck(id),
            Mode::Grid => self.grid.focus = Some(id),
            Mode::Split => self.split.focus = Some(id),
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

    fn pin(&mut self, id: WindowId, origin: UnderPin) {
        let tile = self.tiles.get_mut(&id).unwrap();
        if tile.pinned_from.is_some() {
            return;
        }
        if self.raised == Some(id) {
            self.raised = None;
        }
        tile.pinned_from = Some(origin);
        self.pins.push(id);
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
        self.pin(id, origin);
        true
    }

    /// Place an initial float above even an expanded neighbor. Updating a
    /// pin's bounds keeps its stack position and original return layer.
    pub fn set_pinned_bounds(&mut self, id: WindowId, bounds: Rect) -> bool {
        if self.summoned(id) || self.expansion.is_some_and(|(window, _)| window == id) {
            return false;
        }
        if !self.set_float_bounds(id, Some(bounds)) {
            return false;
        }
        self.pin(id, UnderPin::Float);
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

    /// Positive logical deltas reveal later columns or bands.
    pub fn pan(&mut self, delta: i32) {
        if self.mode.is_strip() {
            self.strip.pan = self.strip.panned(delta);
        }
    }

    /// Follow the keyboard owner for insertion without changing a saved tab,
    /// centering target or scroll anchor.
    pub fn resume(&mut self, owner: WindowId) {
        if !self.tiles.contains_key(&owner) || !self.tiled(owner) {
            return;
        }
        match self.mode {
            Mode::Scroll | Mode::Vertical => {
                self.strip.focus.get_or_insert(owner);
                self.strip.insert_after = Some(owner);
            }
            Mode::Deck => {
                if self
                    .deck
                    .substitute
                    .or(self.deck.selected)
                    .is_none_or(|id| id == owner)
                    || self.deck_master(owner)
                {
                    self.deck.order.focus = Some(owner);
                }
            }
            Mode::Split => self.split.focus = Some(owner),
            Mode::Monocle => self.monocle.focus = Some(owner),
            Mode::Master | Mode::Grid => {}
        }
    }

    /// Offer an authorized first buffer the covered tile on the next
    /// solve. An unusable buffer must not displace the existing selection.
    pub fn reveal_on_map(&mut self, window: WindowId) {
        if !self.tiles.contains_key(&window) || !self.tiled(window) {
            return;
        }
        match self.mode {
            Mode::Deck => self.deck.opening = Some(window),
            Mode::Monocle => self.monocle.focus = Some(window),
            _ => {}
        }
    }

    /// After a move, expose the destination tile. In a strip retain the
    /// displayed pan and move only as far as needed to show its column.
    pub fn reveal(&mut self, window: WindowId, delta: i32) {
        if !self.tiles.contains_key(&window) || !self.tiled(window) {
            return;
        }
        match self.mode {
            Mode::Scroll | Mode::Vertical => {
                self.strip.select(window);
                self.strip.expose(window, None, delta);
            }
            Mode::Deck => self.select_deck(window),
            Mode::Split => self.split.focus = Some(window),
            Mode::Monocle => self.monocle.focus = Some(window),
            Mode::Master | Mode::Grid => {}
        }
    }

    /// Resize along the strip axis (height in a vertical strip) and remember
    /// the preset for this member on expulsion.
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
    /// Strip targets are physical edges. Separate groups along the scroll
    /// axis and split the hit group across it.
    pub fn place(&mut self, id: WindowId, target: Target) -> bool {
        let Some(tile) = self.tiles.get(&id) else {
            return false;
        };
        if id == target.window || !self.tiles.contains_key(&target.window) {
            return false;
        }
        let order = match self.mode {
            Mode::Scroll | Mode::Vertical => {
                let preset = tile.presets[self.mode.strip_index()];
                let direction = self.mode.direction(target.direction);
                self.strip.place(
                    id,
                    preset,
                    Target {
                        direction,
                        ..target
                    },
                    &self.tiles,
                );
                return true;
            }
            Mode::Split => {
                self.split
                    .place(id, target, self.tiles[&target.window].terminal());
                return true;
            }
            Mode::Master => &mut self.master,
            Mode::Deck => &mut self.deck.order,
            Mode::Grid => &mut self.grid,
            Mode::Monocle => &mut self.monocle,
        };
        reorder(&mut order.windows, id, target, &self.tiles);
        true
    }

    /// Exchange whole columns in the strip or individual entries otherwise.
    pub fn swap_groups(&mut self, a: WindowId, b: WindowId) -> bool {
        match self.mode {
            Mode::Scroll | Mode::Vertical => {
                let (Some(a), Some(b)) = (self.strip.column(a), self.strip.column(b)) else {
                    return false;
                };
                self.strip.columns.swap(a, b);
                true
            }
            Mode::Master => self.master.swap(a, b),
            Mode::Deck => self.deck.order.swap(a, b),
            Mode::Grid => self.grid.swap(a, b),
            Mode::Split => self.split.swap(a, b),
            Mode::Monocle => self.monocle.swap(a, b),
        }
    }
}

#[cfg(test)]
mod tests;
