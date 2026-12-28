//! Audit the requests Smithay 0.7 delegates before the first role commit.
//! xdg_surface is not itself a role: it must nevertheless reject a premature
//! wl_surface.attach, including one that is never followed by a commit.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_popup::{self, XdgPopup};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_positioner::{
    self, XdgPositioner,
};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_surface::{self, XdgSurface};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::XdgToplevel;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_wm_base::{self, XdgWmBase};
use smithay::reexports::wayland_server::backend::{ClientId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_callback::WlCallback;
use smithay::reexports::wayland_server::protocol::wl_compositor::WlCompositor;
use smithay::reexports::wayland_server::protocol::wl_region::WlRegion;
use smithay::reexports::wayland_server::protocol::wl_subcompositor::WlSubcompositor;
use smithay::reexports::wayland_server::protocol::wl_surface::{self, WlSurface};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, Resource, Weak, delegate_dispatch,
    delegate_global_dispatch,
};
use smithay::utils::{Logical, Rectangle};
use smithay::wayland::compositor::{
    BufferAssignment, CompositorState, RegionUserData, SurfaceAttributes, SurfaceUserData,
    with_states,
};
use smithay::wayland::shell::xdg::{
    XdgPositionerUserData, XdgShellState, XdgShellSurfaceUserData, XdgSurfaceUserData,
    XdgWmBaseUserData,
};

use super::{State, buffer};

#[derive(Default)]
pub(super) struct ShellObjects {
    surfaces: HashSet<ObjectId>,
    // Smithay 0.7 rejects zero (not just negative) anchor extents. Preserve the
    // exact rectangle for both initial placement and subsequent repositioning.
    zero_anchors: HashMap<ObjectId, Rectangle<i32, Logical>>,
    pub anchor: Option<Rectangle<i32, Logical>>,
}

struct Initial {
    surface: Weak<XdgSurface>,
    acknowledged: bool,
}

pub(super) fn set_acknowledged(surface: &WlSurface, value: bool) {
    with_states(surface, |data| {
        if let Some(initial) = data.data_map.get::<RefCell<Initial>>() {
            initial.borrow_mut().acknowledged = value;
        }
    });
}

pub(super) fn has_xdg_surface(surface: &WlSurface) -> bool {
    with_states(surface, |data| {
        data.data_map
            .get::<RefCell<Initial>>()
            .is_some_and(|initial| initial.borrow().surface.is_alive())
    })
}

fn validate(base: &XdgWmBase, surface: &WlSurface) -> bool {
    let (assigned, attached) = with_states(surface, |data| {
        let attached = matches!(
            data.cached_state
                .get::<SurfaceAttributes>()
                .pending()
                .buffer,
            Some(BufferAssignment::NewBuffer(_))
        );
        (data.role.is_some(), attached)
    });
    if assigned || has_xdg_surface(surface) {
        base.post_error(xdg_wm_base::Error::Role, "surface already assigned");
    } else if attached || buffer::attached(surface) {
        base.post_error(
            xdg_wm_base::Error::InvalidSurfaceState,
            "surface already has a buffer",
        );
    } else {
        return true;
    }
    false
}

impl Dispatch<XdgWmBase, XdgWmBaseUserData> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        base: &XdgWmBase,
        request: xdg_wm_base::Request,
        data: &XdgWmBaseUserData,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let xdg_wm_base::Request::GetXdgSurface { surface, .. } = &request {
            if !validate(base, surface) {
                return;
            }
            // New<XdgSurface> and Smithay both hide the child handle. During
            // this request the backend has registered exactly one new object.
            // Scan only this client's IDs, once per xdg_surface creation, never
            // on the commit/attach hot path. IDs include client and generation.
            let mut child = None;
            let _ = display
                .backend_handle()
                .with_all_objects_for(client.id(), |id| {
                    if id.interface().name == XdgSurface::interface().name
                        && !state.objects.surfaces.contains(&id)
                    {
                        child = Some(id);
                    }
                });
            let Some((id, xdg)) = child.and_then(|id| {
                XdgSurface::from_id(display, id.clone())
                    .ok()
                    .map(|surface| (id, surface))
            }) else {
                base.post_error(
                    xdg_wm_base::Error::InvalidSurfaceState,
                    "missing xdg_surface",
                );
                return;
            };
            state.objects.surfaces.insert(id);
            with_states(surface, |data| {
                let initial = || Initial {
                    surface: xdg.downgrade(),
                    acknowledged: false,
                };
                if let Some(old) = data.data_map.get::<RefCell<Initial>>() {
                    old.replace(initial());
                } else {
                    data.data_map.insert_if_missing(|| RefCell::new(initial()));
                }
            });
        }
        XdgShellState::request(state, client, base, request, data, display, init);
    }

    fn destroyed(state: &mut Self, client: ClientId, base: &XdgWmBase, data: &XdgWmBaseUserData) {
        XdgShellState::destroyed(state, client, base, data);
    }
}

impl Dispatch<WlSurface, SurfaceUserData> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        surface: &WlSurface,
        request: wl_surface::Request,
        data: &SurfaceUserData,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, wl_surface::Request::Commit) {
            if !state.lock_commit(surface) || !state.layer_commit(surface) {
                return;
            }
            return super::subsurface::commit(state, client, surface, display, init, true);
        }
        if matches!(request, wl_surface::Request::Destroy) {
            // Send leave while this client's surface is still a live resource.
            state.lock_destroyed(surface);
        }
        if matches!(
            request,
            wl_surface::Request::Attach {
                buffer: Some(_),
                ..
            }
        ) {
            if !state.layer_attach(surface) {
                return;
            }
            if super::decoration::reject_attach(surface, client, display) {
                return;
            }
            let unconfigured = with_states(surface, |data| {
                let initial = data.data_map.get::<RefCell<Initial>>()?.borrow();
                if initial.acknowledged {
                    None
                } else {
                    initial.surface.upgrade().ok()
                }
            });
            if let Some(xdg) = unconfigured {
                xdg.post_error(
                    xdg_surface::Error::UnconfiguredBuffer,
                    "buffer attached before initial configure acknowledgement",
                );
                return;
            }
        }
        CompositorState::request(state, client, surface, request, data, display, init);
    }

    fn destroyed(state: &mut Self, client: ClientId, surface: &WlSurface, data: &SurfaceUserData) {
        state.buffers.destroyed(surface);
        CompositorState::destroyed(state, client, surface, data);
    }
}

impl Dispatch<XdgPositioner, XdgPositionerUserData> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        positioner: &XdgPositioner,
        request: xdg_positioner::Request,
        data: &XdgPositionerUserData,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let xdg_positioner::Request::SetAnchorRect {
            x,
            y,
            width,
            height,
        } = request
        {
            if width.min(height) == 0 {
                state.objects.zero_anchors.insert(
                    positioner.id(),
                    Rectangle::new((x, y).into(), (width, height).into()),
                );
                return;
            }
            state.objects.zero_anchors.remove(&positioner.id());
        }
        XdgShellState::request(state, client, positioner, request, data, display, init);
    }

    fn destroyed(
        state: &mut Self,
        _: ClientId,
        positioner: &XdgPositioner,
        _: &XdgPositionerUserData,
    ) {
        state.objects.zero_anchors.remove(&positioner.id());
    }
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
        if let xdg_surface::Request::GetPopup { positioner, .. } = &request {
            state.objects.anchor = state.objects.zero_anchors.get(&positioner.id()).copied();
        }
        XdgShellState::request(state, client, resource, request, data, display, init);
        state.objects.anchor = None;
    }

    fn destroyed(state: &mut Self, _: ClientId, surface: &XdgSurface, _: &XdgSurfaceUserData) {
        state.objects.surfaces.remove(&surface.id());
    }
}

impl Dispatch<XdgPopup, XdgShellSurfaceUserData> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &XdgPopup,
        request: xdg_popup::Request,
        data: &XdgShellSurfaceUserData,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let xdg_popup::Request::Reposition { positioner, .. } = &request {
            state.objects.anchor = state.objects.zero_anchors.get(&positioner.id()).copied();
        }
        XdgShellState::request(state, client, resource, request, data, display, init);
        state.objects.anchor = None;
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        popup: &XdgPopup,
        data: &XdgShellSurfaceUserData,
    ) {
        XdgShellState::destroyed(state, client, popup, data);
    }
}

delegate_global_dispatch!(State: [XdgWmBase: ()] => XdgShellState);
delegate_dispatch!(State: [XdgToplevel: XdgShellSurfaceUserData] => XdgShellState);
delegate_global_dispatch!(State: [WlCompositor: ()] => CompositorState);
delegate_global_dispatch!(State: [WlSubcompositor: ()] => CompositorState);
delegate_dispatch!(State: [WlCompositor: ()] => CompositorState);
delegate_dispatch!(State: [WlSubcompositor: ()] => CompositorState);
delegate_dispatch!(State: [WlRegion: RegionUserData] => CompositorState);
delegate_dispatch!(State: [WlCallback: ()] => CompositorState);
