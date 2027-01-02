//! A surface can have one outstanding constraint for our seat. Own its
//! lifetime here: a generic pointer leave must not unlock an inactive object
//! or consume a one-shot that never received its first activation.

use std::collections::hash_map::Entry;
use std::sync::Arc;

use smithay::input::pointer::PointerHandle;
use smithay::wayland::compositor::{
    Cacheable, RegionAttributes, SurfaceAttributes, SurfaceData, get_region_attributes, with_states,
};
use wayland_protocols::wp::pointer_constraints::zv1::server::zwp_confined_pointer_v1::{
    self as confined, ZwpConfinedPointerV1 as Confined,
};
use wayland_protocols::wp::pointer_constraints::zv1::server::zwp_locked_pointer_v1::{
    self as locked, ZwpLockedPointerV1 as Locked,
};
use wayland_protocols::wp::pointer_constraints::zv1::server::zwp_pointer_constraints_v1::{
    self as manager, Lifetime, ZwpPointerConstraintsV1 as Manager,
};
use wayland_server::backend::{ClientId, ObjectId};
use wayland_server::protocol::wl_region::WlRegion;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
};

use super::{Constraint, Constraints, State, WlSurface};

impl Constraints {
    pub(in crate::session) fn new(display: &DisplayHandle) -> Self {
        display.create_global::<State, Manager, _>(1, ());
        Self::default()
    }
}

pub(super) enum Handle {
    Lock(Locked),
    Confine(Confined),
}

impl Handle {
    pub(super) fn id(&self) -> ObjectId {
        match self {
            Self::Lock(handle) => handle.id(),
            Self::Confine(handle) => handle.id(),
        }
    }

    pub(super) fn set_active(&self, active: bool) {
        match (self, active) {
            (Self::Lock(handle), true) => handle.locked(),
            (Self::Lock(handle), false) => handle.unlocked(),
            (Self::Confine(handle), true) => handle.confined(),
            (Self::Confine(handle), false) => handle.unconfined(),
        }
    }
}

// Use the surface transaction, including synchronized subsurfaces. A null
// region is an update, not the absence of one. The originating protocol ID
// prevents a late commit from changing a replacement constraint.
struct Updated;

struct Change {
    owner: ObjectId,
    region: Option<RegionAttributes>,
}

#[derive(Default)]
struct Region(Option<Arc<Change>>);

// Latch both masks with the pixels. Never arm a one-shot by intersecting
// a new constraint with an old surface input region (or vice versa).
#[derive(Clone)]
pub(in crate::session) struct Regions {
    pub(in crate::session) input: Option<RegionAttributes>,
    change: Option<Arc<Change>>,
}

impl Regions {
    pub(in crate::session) fn current(data: &SurfaceData) -> Self {
        let input = data
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .input_region
            .clone();
        let change = data
            .data_map
            .get::<Updated>()
            .and_then(|_| data.cached_state.get::<Region>().current().0.clone());
        Self { input, change }
    }

    pub(in crate::session) fn same_constraint(&self, old: &Self) -> bool {
        self.change.as_ref().map(Arc::as_ptr) == old.change.as_ref().map(Arc::as_ptr)
    }

    pub(super) fn mask<'a>(&'a self, constraint: &'a Constraint) -> Option<&'a RegionAttributes> {
        match &self.change {
            Some(change) if change.owner == constraint.handle.id() => change.region.as_ref(),
            _ => constraint.region.as_ref(),
        }
    }
}

impl Cacheable for Region {
    fn commit(&mut self, _: &DisplayHandle) -> Self {
        std::mem::take(self)
    }

    fn merge_into(self, current: &mut Self, _: &DisplayHandle) {
        if self.0.is_some() {
            *current = self;
        }
    }
}

impl State {
    fn set_constraint_region(
        &self,
        surface: &Weak<WlSurface>,
        id: ObjectId,
        region: Option<WlRegion>,
    ) {
        if let Ok(surface) = surface.upgrade()
            && self
                .constraints
                .live
                .get(&surface.id())
                .is_some_and(|c| c.handle.id() == id)
        {
            let change = Change {
                owner: id,
                region: region.as_ref().map(get_region_attributes),
            };
            with_states(&surface, |states| {
                states.data_map.insert_if_missing(|| Updated);
                states.cached_state.get::<Region>().pending().0 = Some(Arc::new(change));
            });
        }
    }

    fn drop_constraint(&mut self, surface: &Weak<WlSurface>, id: ObjectId) {
        if let Ok(surface) = surface.upgrade()
            && self
                .constraints
                .live
                .get(&surface.id())
                .is_some_and(|c| c.handle.id() == id)
        {
            self.forget_constraint(&surface);
        }
    }
}

impl GlobalDispatch<Manager, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, ());
    }
}

impl Dispatch<Manager, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &Manager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let (handle, surface, pointer, region, lifetime) = match request {
            manager::Request::LockPointer {
                id,
                surface,
                pointer,
                region,
                lifetime,
            } => {
                let lock = init.init(id, surface.downgrade());
                (Handle::Lock(lock), surface, pointer, region, lifetime)
            }
            manager::Request::ConfinePointer {
                id,
                surface,
                pointer,
                region,
                lifetime,
            } => {
                let confined = init.init(id, surface.downgrade());
                (
                    Handle::Confine(confined),
                    surface,
                    pointer,
                    region,
                    lifetime,
                )
            }
            _ => return,
        };
        if PointerHandle::<Self>::from_resource(&pointer).as_ref() != Some(&state.pointer) {
            return;
        }
        let Entry::Vacant(slot) = state.constraints.live.entry(surface.id()) else {
            manager.post_error(
                manager::Error::AlreadyConstrained,
                "surface already constrained for this seat",
            );
            return;
        };
        slot.insert(Constraint {
            handle,
            region: region.as_ref().map(get_region_attributes),
            persistent: lifetime == WEnum::Value(Lifetime::Persistent),
        });
        state.sync_constraint();
    }
}

impl Dispatch<Locked, Weak<WlSurface>> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        lock: &Locked,
        request: locked::Request,
        surface: &Weak<WlSurface>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // Position hints are advisory. Preserve the actual seat position.
        if let locked::Request::SetRegion { region } = request {
            state.set_constraint_region(surface, lock.id(), region);
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, lock: &Locked, surface: &Weak<WlSurface>) {
        state.drop_constraint(surface, lock.id());
    }
}

impl Dispatch<Confined, Weak<WlSurface>> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        confined: &Confined,
        request: confined::Request,
        surface: &Weak<WlSurface>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let confined::Request::SetRegion { region } = request {
            state.set_constraint_region(surface, confined.id(), region);
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, confined: &Confined, surface: &Weak<WlSurface>) {
        state.drop_constraint(surface, confined.id());
    }
}
