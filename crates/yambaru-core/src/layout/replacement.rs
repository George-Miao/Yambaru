//! Keep both placements in every order. Only the references to a slot (a
//! viewport anchor, selected tab, requested row share, etc.) change hands.
//! Removing either member still uses the ordinary detach and collapse paths.

use super::{Column, Expansion, Layout, Limits, Mode, Reveal, Strip, Tile};
use crate::WindowId;

#[derive(Clone, Copy, Debug)]
pub(super) enum Pair {
    ReplacedBy(WindowId),
    Replaces {
        terminal: WindowId,
        expansion: Option<Expansion>,
    },
}

// Only donor-first retirement needs an explicit stack position. The rank
// compares like an ordinary ID but is never used to look up a placement.
#[derive(Debug)]
pub(super) struct FloatSlot {
    rank: WindowId,
    owner: WindowId,
}

impl Tile {
    pub(super) fn terminal(&self) -> Option<WindowId> {
        match self.pair {
            Some(Pair::Replaces { terminal, .. }) => Some(terminal),
            _ => None,
        }
    }
}

fn transfer(slot: &mut Option<WindowId>, from: WindowId, to: WindowId) {
    if *slot == Some(from) {
        *slot = Some(to);
    }
}

impl Column {
    // If the child leaves this group, the preference stays with the dormant
    // row. A later edit to another row takes precedence as usual.
    pub(super) fn transfer_row(&mut self, from: WindowId, to: WindowId) -> bool {
        if !self.rows.contains(&to) {
            return false;
        }
        if self.selected == from {
            self.selected = to;
        }
        if let Some((row, _)) = &mut self.height
            && *row == from
        {
            *row = to;
        }
        true
    }
}

impl Strip {
    fn insert_replacement(&mut self, terminal: WindowId, child: WindowId) {
        let index = self.column(terminal).unwrap();
        let column = &mut self.columns[index];
        let row = column.rows.iter().position(|&id| id == terminal).unwrap();
        column.rows.insert(row + 1, child);
        self.next_grouping += 1;
        column.grouping = self.next_grouping;
    }

    fn handoff(&mut self, window: WindowId) {
        self.select(window);
        self.insert_after = Some(window);
        self.reveal = Some(Reveal::Handoff(window));
    }

    fn transfer(&mut self, from: WindowId, to: WindowId) {
        transfer(&mut self.focus, from, to);
        transfer(&mut self.insert_after, from, to);
        let index = self.column(from).unwrap();
        let column = &mut self.columns[index];
        if !column.transfer_row(from, to) {
            // After an expulsion, let removal choose the closest surviving
            // edge instead of jumping the viewport to a different column.
            return;
        }
        if let Some((anchor, _)) = &mut self.anchor
            && *anchor == from
        {
            *anchor = to;
        }
        if let Some(Reveal::Move { window, beside }) = &mut self.reveal {
            if *window == from {
                *window = to;
            }
            transfer(beside, from, to);
        }
    }
}

impl Layout {
    /// Insert a fresh member of the terminal's home workspace. The caller
    /// reconciles eligibility for both placements, including on retirement.
    pub(crate) fn insert_replacement(&mut self, terminal: WindowId, child: WindowId) -> bool {
        if self.tiles.contains_key(&child) {
            return false;
        }
        let Some(source) = self.tiles.get_mut(&terminal).filter(|t| t.pair.is_none()) else {
            return false;
        };
        let mut tile = Tile::new(Limits::default());
        tile.presets = source.presets;
        tile.placement.floating = source.placement.floating;
        tile.pinned_from = source.pinned_from;
        if tile.pinned_from.is_some() {
            let index = self.pins.iter().position(|&id| id == terminal).unwrap();
            self.pins.insert(index + 1, child);
        }
        let expansion = self
            .expansion
            .and_then(|(id, kind)| (id == terminal).then_some(kind));
        if let Some(kind) = expansion {
            self.expansion = Some((child, kind));
        }
        source.pair = Some(Pair::ReplacedBy(child));
        source.placement.visible = false;
        tile.pair = Some(Pair::Replaces {
            terminal,
            expansion,
        });
        self.tiles.insert(child, tile);

        self.strip.insert_replacement(terminal, child);
        self.other_strip.insert_replacement(terminal, child);
        for order in [
            &mut self.master,
            &mut self.deck.order,
            &mut self.grid,
            &mut self.monocle,
        ] {
            let index = order.index(terminal).unwrap();
            order.windows.insert(index + 1, child);
        }
        self.split.insert_replacement(terminal, child);
        self.transfer_slot(terminal, child);

        // A presented fallback may not have been the remembered preference.
        // Select it without centering a manually panned or restored strip.
        if expansion.is_none() && self.tiled(child) {
            match self.mode {
                Mode::Scroll | Mode::Vertical => self.strip.handoff(child),
                Mode::Deck => {
                    self.deck.opening = None;
                    self.deck.order.focus = Some(child);
                }
                Mode::Master | Mode::Grid | Mode::Monocle | Mode::Split => {
                    self.focus(child);
                }
            }
        }
        true
    }

    fn transfer_slot(&mut self, from: WindowId, to: WindowId) {
        self.strip.transfer(from, to);
        self.other_strip.transfer(from, to);
        for slot in [
            &mut self.master.focus,
            &mut self.deck.order.focus,
            &mut self.deck.selected,
            &mut self.deck.substitute,
            &mut self.deck.opening,
            &mut self.grid.focus,
            &mut self.monocle.focus,
            &mut self.split.focus,
        ] {
            transfer(slot, from, to);
        }
        let tile = &self.tiles[&to];
        if tile.placement.floating.is_some() && tile.pinned_from.is_none() {
            transfer(&mut self.raised, from, to);
        }
    }

    pub(super) fn release_pair(
        &mut self,
        id: WindowId,
        pair: Pair,
        focused: impl FnOnce(WindowId) -> bool,
    ) {
        let other = match pair {
            Pair::ReplacedBy(child) => child,
            Pair::Replaces {
                terminal,
                expansion,
            } => {
                self.transfer_slot(id, terminal);
                // The keyboard can have moved on while a manual viewport
                // still remembers the viewer as its centering target.
                if expansion.is_none()
                    && self.mode.is_strip()
                    && self.tiles[&terminal].placement.floating.is_none()
                    && focused(terminal)
                {
                    self.strip.handoff(terminal);
                }
                if let Some(kind) = expansion
                    && self.expansion.is_none_or(|(owner, _)| owner == id)
                {
                    self.expansion = Some((terminal, kind));
                }
                terminal
            }
        };
        self.tiles.get_mut(&other).unwrap().pair = None;
    }

    pub(super) fn release_float_slot(&mut self, id: WindowId, tile: &Tile) {
        let slots = &mut self.inherited_floats;
        let Some(Pair::ReplacedBy(child)) = tile.pair else {
            if tile.inherited_float {
                slots.retain(|slot| slot.owner != id);
            }
            return;
        };
        let viewer = self.tiles.get_mut(&child).unwrap();
        if tile.inherited_float {
            let slot = slots.iter_mut().find(|slot| slot.owner == id).unwrap();
            slot.owner = child;
        } else if tile.placement.floating.is_some() || viewer.placement.floating.is_some() {
            let index = slots.partition_point(|slot| slot.rank <= id);
            slots.insert(
                index,
                FloatSlot {
                    rank: id,
                    owner: child,
                },
            );
        } else {
            return;
        }
        viewer.inherited_float = true;
    }

    // Merge the few inherited positions with ordinary ID order. A live
    // pair shares one position even if its source itself inherited it.
    pub(super) fn float_order(&self) -> impl Iterator<Item = (WindowId, &Tile)> {
        let mut ordinary = self
            .tiles
            .iter()
            .filter(|(_, tile)| !tile.inherited_float && tile.terminal().is_none())
            .peekable();
        let mut inherited = self.inherited_floats.iter().peekable();
        std::iter::from_fn(move || {
            if let Some(slot) =
                inherited.next_if(|slot| ordinary.peek().is_none_or(|&(&id, _)| slot.rank <= id))
            {
                return Some((slot.owner, &self.tiles[&slot.owner]));
            }
            ordinary.next().map(|(&id, tile)| (id, tile))
        })
        .flat_map(|(id, tile)| {
            let next = match tile.pair {
                Some(Pair::ReplacedBy(child)) => Some((child, &self.tiles[&child])),
                _ => None,
            };
            std::iter::once((id, tile)).chain(next)
        })
    }
}
