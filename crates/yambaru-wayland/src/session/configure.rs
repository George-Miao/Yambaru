//! Smithay 0.7's `ensure_configured` reports `not_constructed` even when
//! the role exists. Keep the xdg_surface error target for `unconfigured_buffer`.

use std::cell::Cell;

use smithay::reexports::wayland_protocols::xdg::shell::server::{
    xdg_popup::XdgPopup,
    xdg_positioner::XdgPositioner,
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::XdgWmBase,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, Resource, Weak, delegate_dispatch,
    delegate_global_dispatch,
};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::{
    XdgPositionerUserData, XdgShellState, XdgShellSurfaceUserData, XdgSurfaceUserData,
    XdgWmBaseUserData,
};

use super::State;

struct Initial {
    surface: Weak<XdgSurface>,
    acknowledged: Cell<bool>,
}

pub(super) fn set_acknowledged(surface: &WlSurface, value: bool) {
    with_states(surface, |data| {
        if let Some(initial) = data.data_map.get::<Initial>() {
            initial.acknowledged.set(value);
        }
    });
}

pub(super) fn ready(surface: &WlSurface) -> bool {
    with_states(surface, |data| {
        let initial = data
            .data_map
            .get::<Initial>()
            .expect("xdg_surface dispatched before role commit");
        if initial.acknowledged.get() {
            return true;
        }
        if let Ok(xdg) = initial.surface.upgrade() {
            xdg.post_error(
                xdg_surface::Error::UnconfiguredBuffer,
                "buffer committed before initial configure acknowledgement",
            );
        }
        false
    })
}

impl Dispatch<XdgSurface, XdgSurfaceUserData> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &XdgSurface,
        request: xdg_surface::Request,
        data: &XdgSurfaceUserData,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        // The delegate appends exactly one role on successful construction.
        // A rejected request must never associate an existing client's role.
        let tops = state.shell.toplevel_surfaces().len();
        let popups = state.shell.popup_surfaces().len();
        XdgShellState::request(state, client, resource, request, data, display, init);
        let surface = state
            .shell
            .toplevel_surfaces()
            .get(tops)
            .map(|top| top.wl_surface())
            .or_else(|| {
                state
                    .shell
                    .popup_surfaces()
                    .get(popups)
                    .map(|popup| popup.wl_surface())
            });
        if let Some(surface) = surface {
            with_states(surface, |data| {
                data.data_map.insert_if_missing(|| Initial {
                    surface: resource.downgrade(),
                    acknowledged: Cell::new(false),
                });
            });
        }
    }
}

delegate_global_dispatch!(State: [XdgWmBase: ()] => XdgShellState);
delegate_dispatch!(State: [XdgWmBase: XdgWmBaseUserData] => XdgShellState);
delegate_dispatch!(State: [XdgPositioner: XdgPositionerUserData] => XdgShellState);
delegate_dispatch!(State: [XdgPopup: XdgShellSurfaceUserData] => XdgShellState);
delegate_dispatch!(State: [XdgToplevel: XdgShellSurfaceUserData] => XdgShellState);
