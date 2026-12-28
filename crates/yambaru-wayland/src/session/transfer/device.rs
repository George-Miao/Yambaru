use smithay::input::Seat;
use smithay::input::pointer::Focus;
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_data_device::{self, WlDataDevice};
use smithay::reexports::wayland_server::protocol::wl_data_device_manager::WlDataDeviceManager;
use smithay::reexports::wayland_server::protocol::wl_data_source::{self, WlDataSource};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, Resource, delegate_global_dispatch,
};
use smithay::utils::{Logical, Point};
use smithay::wayland::compositor::{SurfaceAttributes, with_states};
use smithay::wayland::selection::data_device::{
    ClientDndGrabHandler, DataDeviceState, DataDeviceUserData, DataSourceUserData,
};

use super::{Action, Capture, State};

pub(super) struct Drag {
    pub origin: WlSurface,
    source: Option<WlDataSource>,
    icon: Option<WlSurface>,
    offset: Point<i32, Logical>,
}

impl State {
    pub(in super::super) fn drag_icon(&self) -> Option<&WlSurface> {
        self.transfer
            .drag
            .as_ref()?
            .icon
            .as_ref()
            .filter(|icon| icon.is_alive())
    }

    pub(in super::super) fn drag_icon_offset(&self) -> Point<i32, Logical> {
        self.transfer
            .drag
            .as_ref()
            .map(|drag| drag.offset)
            .unwrap_or_default()
    }

    pub(in super::super) fn commit_icon(&mut self, surface: &WlSurface) {
        if let Some(drag) = &mut self.transfer.drag
            && drag.icon.as_ref() == Some(surface)
        {
            with_states(surface, |data| {
                if let Some(delta) = data
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .buffer_delta
                    .take()
                {
                    drag.offset += delta;
                }
            });
        }
    }
}

// Smithay checks the seat and grab serial but not the requester's origin, nor
// whether the grab is still an implicit click. Validate before assigning roles.
impl Dispatch<WlDataDevice, DataDeviceUserData> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        device: &WlDataDevice,
        request: wl_data_device::Request,
        data: &DataDeviceUserData,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wl_data_device::Request::SetSelection { source, .. } = request {
            state.set_clipboard(client, source);
            return;
        }
        let start = matches!(request, wl_data_device::Request::StartDrag { .. });
        if let wl_data_device::Request::StartDrag { origin, serial, .. } = &request
            && (!origin.id().same_client_as(&device.id())
                || state
                    .initiator((*serial).into())
                    .and_then(|press| press.focus)
                    .is_none_or(|(focus, _)| focus != *origin))
        {
            return;
        }
        DataDeviceState::request(state, client, device, request, data, display, init);
        if start && state.dragging() {
            state.refocus();
        }
    }
}

impl Dispatch<WlDataSource, DataSourceUserData> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        source: &WlDataSource,
        request: wl_data_source::Request,
        data: &DataSourceUserData,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        DataDeviceState::request(state, client, source, request, data, display, init);
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        source: &WlDataSource,
        data: &DataSourceUserData,
    ) {
        if state
            .transfer
            .drag
            .as_ref()
            .and_then(|drag| drag.source.as_ref())
            == Some(source)
        {
            state.cancel_transfer(state.time());
        }
        state.clipboard_destroyed(source);
        DataDeviceState::destroyed(state, client, source, data);
    }
}

impl ClientDndGrabHandler for State {
    fn started(&mut self, source: Option<WlDataSource>, icon: Option<WlSurface>, _: Seat<Self>) {
        let pointer = self.pointer.clone();
        let (serial, mut start) = pointer
            .with_grab(|serial, grab| (serial, grab.start_data().clone()))
            .expect("validated implicit grab");
        let (origin, _) = start.focus.take().expect("validated pointer focus");
        // Smithay copies the grab start data immediately after this callback.
        // Own origin lifetime here: otherwise a dead focus makes Smithay unset
        // (and potentially drop) before we can revoke the destination offer.
        pointer.set_grab(
            self,
            Capture {
                start,
                action: Action::Drain,
            },
            serial,
            Focus::Keep,
        );
        self.transfer.hover = None;
        self.transfer.drag = Some(Drag {
            origin,
            source,
            icon,
            offset: Point::default(),
        });
        self.trigger = None;
        self.dirty = true;
    }

    fn dropped(&mut self, _: Option<WlSurface>, _: bool, _: Seat<Self>) {
        self.transfer.drag = None;
        self.dirty = true;
    }
}

delegate_global_dispatch!(State: [WlDataDeviceManager: ()] => DataDeviceState);
