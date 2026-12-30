//! Only the current pointer enter can own a lock or confinement. Recovery
//! blocks replacement constraints until the seat enters a surface again.

use std::collections::HashMap;

use protocol::Handle;
pub(in crate::session) use protocol::Regions;
use smithay::input::pointer::CursorImageStatus;
use smithay::utils::Serial;
use smithay::wayland::compositor::RegionAttributes;
use wayland_server::Resource;
use wayland_server::backend::ObjectId;
use wayland_server::protocol::wl_surface::WlSurface;

use super::{Hit, Position, State, confine};

mod protocol;

#[derive(Default)]
pub(in crate::session) struct Constraints {
    live: HashMap<ObjectId, Constraint>,
    active: Option<ObjectId>,
    escaped: Option<Serial>,
}

struct Constraint {
    handle: Handle,
    region: Option<RegionAttributes>,
    persistent: bool,
}

impl Constraints {
    fn release(&mut self) {
        let Some(id) = self.active.take() else { return };
        let c = &self.live[&id];
        c.handle.set_active(false);
        if !c.persistent {
            self.live.remove(&id);
        }
    }

    fn active(&self, surface: &WlSurface) -> Option<&Constraint> {
        let id = self.active.as_ref().filter(|id| **id == surface.id())?;
        self.live.get(id)
    }
}

impl State {
    pub(super) fn escape_constraint(&mut self) {
        if self.constraints.active.is_none() {
            return;
        }
        self.constraints.release();
        self.constraints.escaped = self.pointer.last_enter();
        if matches!(self.cursor, CursorImageStatus::Hidden) {
            self.cursor = CursorImageStatus::default_named();
        }
        self.dirty = true;
    }

    pub(in crate::session) fn forget_constraint(&mut self, surface: &WlSurface) {
        let id = surface.id();
        self.constraints.live.remove(&id);
        if self.constraints.active.as_ref() == Some(&id) {
            self.constraints.active = None;
            self.dirty = true;
        }
    }

    fn constraint_target(&self) -> Option<ObjectId> {
        if !self.pointer_inside || self.locked() || self.navigation_blocked() || self.drag_active()
        {
            return None;
        }
        let surface = self.pointer.current_focus()?;
        let id = surface.id();
        let constraint = self.constraints.live.get(&id)?;
        let location = self.pointer.current_location();
        let plane = self.constraint_plane(&surface, location)?;
        let point = plane.entered(location);
        let regions = plane.regions();
        if self.button_focus() {
            // An implicit press retains its original focus even when layout
            // changes move the stationary pointer outside the new hit area.
            let head = self.space.output_under(location).next()?;
            if !plane
                .bounds(self.space.output_geometry(head)?.to_f64())?
                .contains(point)
                || !plane.inside_contour(point)
                || regions
                    .input
                    .as_ref()
                    .is_some_and(|r| !r.contains(point.to_i32_floor()))
            {
                return None;
            }
        }
        regions
            .mask(constraint)
            .is_none_or(|region| region.contains(point.to_i32_floor()))
            .then_some(id)
    }

    pub(in crate::session) fn sync_constraint(&mut self) {
        if self.constraints.live.is_empty() {
            return;
        }
        if let Some(escaped) = self.constraints.escaped {
            if self.pointer.last_enter() == Some(escaped) {
                return;
            }
            self.constraints.escaped = None;
        }
        let next = self.constraint_target();
        if self.constraints.active == next {
            return;
        }
        self.constraints.release();
        if let Some(id) = next {
            self.constraints.live[&id].handle.set_active(true);
            self.constraints.active = Some(id);
            self.suppress_shortcuts();
        }
        self.dirty = true;
    }

    // Deliver relative input separately, with unmodified deltas.
    pub(super) fn motion_target(&self, wanted: Position) -> Option<(Position, Option<Hit>)> {
        let Some(active) = self.constraints.active.as_ref() else {
            let location = self.clamp(wanted);
            return Some((location, self.pointer_hit(location)));
        };
        let constraint = &self.constraints.live[active];
        if matches!(constraint.handle, Handle::Lock(_)) {
            return None;
        }
        let start = self.pointer.current_location();
        let surface = self.pointer.current_focus().filter(|s| s.id() == *active)?;
        let plane = self.constraint_plane(&surface, start)?;
        let head = self.space.output_under(start).next()?;
        let bounds = plane.bounds(self.space.output_geometry(head)?.to_f64())?;
        let regions = plane.regions();
        let local = confine::clip(
            plane.entered(start),
            plane.local(wanted),
            bounds,
            regions.input.as_ref(),
            regions.mask(constraint),
            |p| plane.inside_contour(p),
        )?;
        let location = plane.global(local);
        let hit = self.pointer_hit(location);
        // An implicit grab keeps the recipient even if the eventual focus
        // is a popup. Otherwise never inject motion into another surface.
        if !self.button_focus() && hit.as_ref().is_none_or(|(target, _)| *target != surface) {
            return None;
        }
        Some((location, hit))
    }

    pub(in crate::session) fn pointer_constrained(&self) -> bool {
        self.constraints.active.is_some()
    }

    pub(super) fn pointer_locked(&self, surface: &WlSurface) -> bool {
        self.constraints
            .active(surface)
            .is_some_and(|c| matches!(c.handle, Handle::Lock(_)))
    }
}
