use std::collections::BTreeMap;
use std::sync::Arc;

use super::{Client, Output, Scene};
use crate::control::{Control, Lifetime, Role, Target};
use crate::geometry::{Point, Rect, Size};
use crate::layout::{
    ColumnEdit, CoordinateOverflow, Direction, Layer, Layout, Mapping, MasterEdit, Mode, SplitEdit,
    Target as Edge,
};
use crate::{Placement, WindowId, WorkspaceId};

/// `Visible` can go straight to the ordinary keyboard-transfer path. A
/// clipped slot first needs a layout solve; neither variant grants input.
#[derive(Debug, Eq, PartialEq)]
pub enum Neighbor {
    Visible(Target),
    Reveal(Reveal),
}

/// A stable shortcut key, not an application identity or a path.
pub fn valid_shortcut_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScratchChange {
    Hidden,
    Shown(Placement),
}

/// One request across a reveal solve, not an authorization to focus whichever
/// window happens to occupy the same column afterwards.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Reveal {
    serial: u64,
    origin: Lifetime,
    destination: Target,
    joined: u64,
    owner: Option<Lifetime>,
}

impl Reveal {
    pub(super) fn workspace(&self) -> WorkspaceId {
        self.destination.placement.workspace
    }
}

impl Scene {
    /// Whether another eligible maximized or fullscreen resident excludes
    /// this slot. As in `sync_members`, leaving and rejoining ends expansion.
    pub fn covered(&self, placement: Placement) -> bool {
        let workspace = placement.workspace;
        let Some(state) = self.layouts.get(&workspace) else {
            return false;
        };
        let Some((window, _)) = state.layout.expansion() else {
            return false;
        };
        let resident = Placement { window, workspace };
        let current = |p| {
            self.desktop
                .slot_join(p)
                .is_some_and(|join| join <= state.last_join)
        };
        resident != placement
            && !self.desktop.is_scratchpad(placement.window)
            && !self.desktop.is_scratchpad(window)
            && !(state.layout.always_on_top(placement.window) && current(placement))
            && current(resident)
            && self.desktop.allows(resident)
    }

    /// Store the presented owner, or release a summoned pad to its
    /// ordinary placements. Neither action changes the home or any tags.
    pub fn stash(&mut self, from: Lifetime, output: Rect, committed: Size) -> bool {
        if self.control.grab().is_some() || !self.anchored(from) {
            return false;
        }
        let p = from.target().placement;
        if self.desktop.summoned() == Some(p) {
            self.desktop.release_scratchpad();
            if self.desktop.is_visible(p) && !self.covered(p) {
                self.focus(p).expect("restored local member");
            }
        } else {
            let Some(bounds) = self
                .layout(p.workspace)
                .and_then(|l| l.float_request(p.window, output, committed))
            else {
                return false;
            };
            self.desktop.stash(p.window, bounds);
        }
        self.control.command();
        true
    }

    /// Store a newly opened window on its first buffer. This is not a seat
    /// command: even a late arrival leaves the current selection and focus
    /// alone. A separate toggle can summon it if the launch is still current.
    pub fn register_scratchpad(
        &mut self,
        window: WindowId,
        name: Arc<str>,
        area: Rect,
        committed: Size,
    ) -> bool {
        let Some(workspace) = self.desktop.home(window) else {
            return false;
        };
        if !valid_shortcut_name(&name)
            || self.desktop.is_scratchpad(window)
            || !self.desktop.allows(Placement { window, workspace })
            || self.desktop.named_scratchpad(&name).is_some()
        {
            return false;
        }
        // A fully reserved output has no center yet. Hold the committed
        // request at the work origin for the usual float clamp on projection.
        let bounds = self
            .layout_mut(workspace)
            .expect("live home")
            .float_request(window, area, committed)
            .unwrap_or(Rect {
                origin: Point::default(),
                size: committed,
            });
        self.desktop.store_scratchpad(window, Some(name), bounds);
        true
    }

    /// Toggle only this name. A missing or locally suppressed pad cannot
    /// hide another one or substitute a different window from the pool.
    pub fn toggle_named_scratchpad(
        &mut self,
        workspace: WorkspaceId,
        name: &str,
    ) -> Option<ScratchChange> {
        let window = self.desktop.named_scratchpad(name)?;
        self.change_scratchpad(workspace, false, Some(window))
    }

    /// A selection proposes a target, not an input grant. The caller must
    /// resolve the placement after solve and wait for a successful flip.
    pub fn toggle_scratchpad(
        &mut self,
        workspace: WorkspaceId,
        cycle: bool,
    ) -> Option<ScratchChange> {
        self.change_scratchpad(workspace, cycle, None)
    }

    /// Reverse a dismissal without substituting a later addition to the
    /// pool or displacing another scratchpad that has since been shown.
    pub fn recall_scratchpad(&mut self, pad: Placement) -> bool {
        self.desktop.summoned().is_none()
            && self.change_scratchpad(pad.workspace, false, Some(pad.window))
                == Some(ScratchChange::Shown(pad))
    }

    fn change_scratchpad(
        &mut self,
        workspace: WorkspaceId,
        cycle: bool,
        target: Option<WindowId>,
    ) -> Option<ScratchChange> {
        if self.control.grab().is_some()
            || self.desktop.sleeping()
            || self.desktop.active(self.desktop.output(workspace)?) != Some(workspace)
        {
            return None;
        }
        let change = if !cycle
            && self.desktop.summoned().is_some_and(|p| {
                p.workspace == workspace && target.is_none_or(|window| window == p.window)
            }) {
            self.desktop.dismiss();
            ScratchChange::Hidden
        } else {
            ScratchChange::Shown(self.desktop.summon(workspace, cycle, target)?)
        };
        self.control.command();
        Some(change)
    }

    /// Add a local reason on every workspace of this display without
    /// moving the window's home or granting control of an incoming view.
    pub fn toggle_sticky(&mut self, from: Lifetime, output: Rect, committed: Size) -> bool {
        if self.control.grab().is_some() || !self.anchored(from) {
            return false;
        }
        let placement = from.target().placement;
        if self.desktop.is_scratchpad(placement.window) {
            return false;
        }
        let bounds = if self.desktop.is_sticky(placement) {
            None
        } else {
            let Some(request) = self
                .layout(placement.workspace)
                .and_then(|layout| layout.float_request(placement.window, output, committed))
            else {
                return false;
            };
            Some(request)
        };
        self.desktop
            .set_sticky(placement, bounds)
            .expect("current controlling placement");
        self.control.command();
        true
    }

    /// Suppress every placement of the presented keyboard owner. The next
    /// solve withdraws its views without retiring any layout slots.
    pub fn minimize(&mut self, from: Lifetime) -> bool {
        if self.control.grab().is_some() || !self.anchored(from) {
            return false;
        }
        if self
            .desktop
            .set_minimized(from.target().placement.window, true)
            .is_err()
        {
            return false;
        }
        self.control.command();
        true
    }

    /// Undo the latest eligible minimize here, including a tag match. Reveal
    /// locally but leave control and keyboard transfer to solve and
    /// presentation.
    pub fn restore_minimized(&mut self, workspace: WorkspaceId) -> Option<Placement> {
        if self.control.grab().is_some() {
            return None;
        }
        let placement = self.desktop.restorable(workspace)?;
        if self.covered(placement) {
            return None;
        }
        self.desktop
            .set_minimized(placement.window, false)
            .expect("restorable window is live");
        self.focus(placement)
            .expect("restored member is not hidden");
        self.control.command();
        Some(placement)
    }

    /// Change only the controlling placement. Neighbors need a live
    /// buffer, not a visible clip: the strip follows the edited member.
    pub fn edit_column(
        &mut self,
        from: Lifetime,
        edit: ColumnEdit,
        mapped: impl FnMut(WindowId) -> bool,
    ) -> bool {
        self.edit_tile(from, |layout, _, id| layout.edit_column(id, edit, mapped))
    }

    /// Adjust the controlling workspace's master column. Covered deck tabs
    /// count as mapped members even though they have no current view.
    pub fn edit_master(
        &mut self,
        from: Lifetime,
        edit: MasterEdit,
        output: Rect,
        mapped: impl FnMut(WindowId) -> bool,
    ) -> bool {
        self.edit_tile(from, |layout, _, id| {
            layout.edit_master(id, edit, output, mapped)
        })
    }

    /// Rotate or resize the nearest split with a sibling in the accepted
    /// image. A mapped surface with no visible cell cannot take the edit.
    pub fn edit_split(
        &mut self,
        from: Lifetime,
        edit: SplitEdit,
        mut displayed: impl FnMut(WindowId) -> bool,
    ) -> bool {
        let Target { placement, output } = from.target();
        self.edit_tile(from, |layout, control, id| {
            layout.edit_split(id, edit, |window| {
                let target = Target {
                    placement: Placement {
                        window,
                        ..placement
                    },
                    output,
                };
                control.view(target).is_some() && displayed(window)
            })
        })
    }

    fn edit_tile(
        &mut self,
        from: Lifetime,
        apply: impl FnOnce(&mut Layout, &Control, WindowId) -> bool,
    ) -> bool {
        if self.control.grab().is_some() || !self.anchored(from) {
            return false;
        }
        let p = from.target().placement;
        let state = self.layouts.get_mut(&p.workspace).expect("live owner");
        state.sync_members(&self.desktop, p.workspace);
        if !apply(&mut state.layout, &self.control, p.window) {
            return false;
        }
        self.desktop.focus(p).expect("unchanged membership");
        self.control.command();
        true
    }

    /// Relocate the presented keyboard owner's home on its controlling head.
    /// Like a drop, this reveals a clipped column but does not switch the
    /// workspace or grant input. The caller follows the placement after solve.
    pub fn move_home(&mut self, from: Lifetime, workspace: WorkspaceId) -> Option<Placement> {
        let origin = from.target();
        let window = origin.placement.window;
        let placement = Placement { window, workspace };
        if !self.anchored(from)
            || self.control.grab().is_some()
            || self.desktop.is_scratchpad(window)
            || self.desktop.output(workspace) != Some(origin.output)
            || workspace == origin.placement.workspace
            || !self.desktop.allows(placement)
            || self.covered(placement)
        {
            return None;
        }
        self.desktop.move_home(window, workspace).ok()?;
        self.layout_mut(workspace)
            .expect("destination contains the moved window")
            .reveal(window, 0);
        Some(placement)
    }

    /// Move the active strip group together. A shared destination placement
    /// already has its own order and group, so never detach it to make room.
    /// As with `move_home`, the caller follows the owner after the next solve.
    pub fn move_column(
        &mut self,
        from: Lifetime,
        workspace: WorkspaceId,
        mut presented: impl FnMut(Target) -> bool,
    ) -> Option<Placement> {
        let origin = from.target();
        let source = origin.placement;
        let layout = &self.layouts.get(&source.workspace)?.layout;
        let Some(rows @ [_, _, ..]) = layout.column_members(source.window) else {
            return self.move_home(from, workspace);
        };
        // A terminal keeps a dormant row, not a second resident to move.
        // Snapshot before moving the child makes that row eligible again.
        let dormant = |&window: &WindowId| self.desktop.replaced(Placement { window, ..source });
        let moving;
        let rows = if rows.iter().any(dormant) {
            moving = rows
                .iter()
                .copied()
                .filter(|id| !dormant(id))
                .collect::<Vec<_>>();
            if moving.len() < 2 {
                return self.move_home(from, workspace);
            }
            moving.as_slice()
        } else {
            rows
        };
        if !self.anchored(from)
            || self.control.grab().is_some()
            || self.desktop.output(workspace) != Some(origin.output)
            || workspace == source.workspace
            || self.layout(workspace).is_some_and(|l| !l.mode().is_strip())
        {
            return None;
        }
        for &window in rows {
            let target = Target {
                placement: Placement { window, ..source },
                ..origin
            };
            let destination = Placement { window, workspace };
            if self.desktop.home(window) != Some(source.workspace)
                || self.desktop.is_scratchpad(window)
                || layout.layer(window) != Some(Layer::Tile)
                || self
                    .control
                    .lifetime(target)
                    .is_none_or(|l| !self.anchored(l))
                || !presented(target)
                || self.desktop.is_member(destination)
                || !self.desktop.allows(destination)
                || self.covered(destination)
            {
                return None;
            }
        }

        // Only the first home can need a new tail. Once it succeeds all
        // remaining homes and the now persistent destination are live.
        let residents = self.desktop.members(workspace).count();
        let mut previous = rows[0];
        self.desktop.move_home(previous, workspace).ok()?;
        for &window in &rows[1..] {
            self.desktop
                .move_home(window, workspace)
                .expect("validated homes and persistent destination");
        }

        // The newly appended memberships are in source row order. Join
        // those slots in the destination's active strip, not its other orders.
        let state = self.layouts.entry(workspace).or_default();
        state.sync_members(&self.desktop, workspace);
        let direction = if state.layout.mode() == Mode::Vertical {
            Direction::Right
        } else {
            Direction::Down
        };
        for window in self.desktop.members(workspace).skip(residents + 1) {
            let edge = Edge {
                window: previous,
                direction,
            };
            assert!(state.layout.place(window, edge));
            previous = window;
        }
        state.layout.reveal(source.window, 0);
        Some(Placement {
            workspace,
            ..source
        })
    }

    /// Start from the keyboard owner's **presented** lifetime. Supply current
    /// committed mapping, including offscreen clients, not just visible views.
    pub fn neighbor(
        &self,
        from: Lifetime,
        direction: Direction,
        head: Output,
        mut mapped: impl FnMut(WindowId) -> bool,
    ) -> Result<Option<Neighbor>, CoordinateOverflow> {
        let Some(layout) = self.navigation_layout(from) else {
            return Ok(None);
        };
        let Placement { window, workspace } = from.target().placement;
        let mut plan = layout
            .project(
                head.area,
                None,
                |id, tile| {
                    self.desktop
                        .is_visible(Placement {
                            window: id,
                            workspace,
                        })
                        .then_some(tile.limits)
                },
                |id| {
                    if mapped(id) {
                        layout.mapping(id)
                    } else {
                        Mapping::Surface(None)
                    }
                },
            )?
            .plan;
        // Provisional clients still consume geometry. Filtering them before
        // solving would change the lane and distance of their neighbors.
        plan.slots.retain(|slot| {
            mapped(slot.window)
                && (plan.mode != Mode::Deck
                    || slot.layer != Layer::Tile
                    || slot
                        .clip
                        .is_none_or(|clip| layout.mapping(slot.window).fits(slot.rect, clip)))
        });
        let Some(next) = plan.neighbor(window, direction) else {
            return Ok(None);
        };
        Ok(self.focus_destination(from, next))
    }

    /// First or last eligible column on the presented owner's strip. A clipped
    /// destination uses the same membership-bound reveal as an arrow key.
    pub fn column_end(
        &self,
        from: Lifetime,
        last: bool,
        mut mapped: impl FnMut(WindowId) -> bool,
    ) -> Option<Neighbor> {
        let Placement { window, workspace } = from.target().placement;
        let next = self
            .navigation_layout(from)?
            .column_end(window, last, |id| {
                let p = Placement {
                    window: id,
                    workspace,
                };
                self.desktop.is_visible(p) && !self.covered(p) && mapped(id)
            })?;
        self.focus_destination(from, next)
    }

    fn navigation_layout(&self, from: Lifetime) -> Option<&Layout> {
        let origin = from.target();
        if !self.anchored(from)
            || self
                .control
                .grab()
                .is_some_and(|id| id.target() != Some(origin))
        {
            return None;
        }
        let workspace = origin.placement.workspace;
        let state = self.layouts.get(&workspace)?;
        (state.last_join == self.desktop.last_join(workspace)).then_some(&state.layout)
    }

    fn focus_destination(&self, from: Lifetime, next: WindowId) -> Option<Neighbor> {
        let origin = from.target();
        let placement = Placement {
            window: next,
            workspace: origin.placement.workspace,
        };
        let destination = Target {
            placement,
            output: origin.output,
        };
        if let Some(live) = self.control.lifetime(destination) {
            return live
                .current(&self.desktop)
                .then_some(Neighbor::Visible(destination));
        }
        if self.control.grab().is_some() {
            return None;
        }
        Some(Neighbor::Reveal(Reveal {
            serial: self.control.serial(),
            origin: from,
            destination,
            joined: self.desktop.joined(placement)?,
            owner: self.controller(next),
        }))
    }

    /// Reveal in the layout only. Remember keyboard focus through the ordinary
    /// transfer path once the destination has a mapped view.
    pub fn reveal(&mut self, request: &Reveal) -> bool {
        let placement = request.destination.placement;
        if request.serial != self.control.serial()
            || !self.anchored(request.origin)
            || !self.reveal_current(request)
            || self.control.view(request.destination).is_some()
        {
            return false;
        }
        if !self
            .layout_mut(placement.workspace)
            .is_some_and(|layout| layout.focus(placement.window))
        {
            return false;
        }
        self.control.command();
        self.revealing = Some(request.clone());
        true
    }

    /// Inspect the commit snapshot before culling. Losing the origin's pixels
    /// to clipping is expected; losing its buffer is not.
    pub(super) fn retain_reveal(&mut self, clients: &BTreeMap<WindowId, Client>) {
        if self.revealing.as_ref().is_some_and(|request| {
            !self.issued(request)
                || [request.origin.target(), request.destination]
                    .iter()
                    .any(|target| {
                        clients
                            .get(&target.placement.window)
                            .is_none_or(|client| client.geometry.is_none())
                    })
        }) {
            self.revealing = None;
        }
    }

    fn issued(&self, request: &Reveal) -> bool {
        request.serial + 1 == self.control.serial() && self.reveal_current(request)
    }

    /// Resolve once, immediately after the reveal solve. An intervening
    /// keyboard transfer or capture supersedes this request even if normal
    /// fallback would have elected the same window on another output.
    pub fn revealed(&mut self, request: Reveal) -> Option<Target> {
        if self.revealing.as_ref() != Some(&request) {
            return None;
        }
        self.revealing = None;
        (self.issued(&request)
            && self.control.role(request.origin.target()) != Some(Role::Preview)
            && self
                .control
                .lifetime(request.destination)?
                .current(&self.desktop))
        .then_some(request.destination)
    }

    fn controller(&self, window: WindowId) -> Option<Lifetime> {
        self.control.lifetime(self.control.owner(window)?)
    }

    pub(super) fn anchored(&self, origin: Lifetime) -> bool {
        origin.current(&self.desktop)
            && self.controller(origin.target().placement.window) == Some(origin)
    }

    fn reveal_current(&self, request: &Reveal) -> bool {
        let placement = request.destination.placement;
        let owner = self.controller(placement.window);
        self.control.grab().is_none()
            && request.origin.current(&self.desktop)
            && self.desktop.joined(placement) == Some(request.joined)
            && self.desktop.is_visible(placement)
            && match request.owner {
                Some(previous) => owner == Some(previous) && previous.current(&self.desktop),
                None => owner.is_none_or(|now| now.target() == request.destination),
            }
    }
}
