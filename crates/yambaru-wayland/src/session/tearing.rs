//! The hint is advisory on every backend. Only an explicit surface commit
//! copies it into a GPU update; a synchronized parent flush must not read
//! newer, uncommitted requests from the child.

use std::cell::Cell;

use smithay::wayland::compositor::{SurfaceData, with_states};
use wayland_protocols::wp::tearing_control::v1::server::wp_tearing_control_manager_v1::{
    self as manager, WpTearingControlManagerV1 as Manager,
};
use wayland_protocols::wp::tearing_control::v1::server::wp_tearing_control_v1::{
    PresentationHint, Request, WpTearingControlV1 as Control,
};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
};

use super::State;

pub(super) fn install(display: &DisplayHandle) {
    display.create_global::<State, Manager, _>(1, ());
}

// None frees the association immediately, but resets the hint only when
// the next update becomes current.
type Pending = Cell<Option<PresentationHint>>;

pub(super) fn requested(data: &SurfaceData) -> bool {
    data.data_map.get::<Pending>().and_then(Cell::get) == Some(PresentationHint::Async)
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
        _: &mut Self,
        _: &Client,
        manager: &Manager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetTearingControl { id, surface } = request {
            init.init(id, surface.downgrade());
            with_states(&surface, |data| {
                let pending = data.data_map.get_or_insert(Pending::default);
                if pending.get().is_some() {
                    manager.post_error(
                        manager::Error::TearingControlExists,
                        "surface already has a tearing control",
                    );
                } else {
                    pending.set(Some(PresentationHint::Vsync));
                }
            });
        }
    }
}

impl Dispatch<Control, Weak<WlSurface>> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Control,
        request: Request,
        surface: &Weak<WlSurface>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Ok(surface) = surface.upgrade() else {
            return;
        };
        with_states(&surface, |data| {
            let pending = data.data_map.get::<Pending>().unwrap();
            match request {
                Request::SetPresentationHint { hint } => {
                    pending.set(Some(hint.into_result().unwrap_or(PresentationHint::Vsync)));
                }
                Request::Destroy => pending.set(None),
                _ => unreachable!("only version 1 is advertised"),
            }
        });
    }
}
