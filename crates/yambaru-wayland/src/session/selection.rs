//! Smithay forwards client-backed offers straight to the source, including
//! after keyboard leave. Publish compositor-backed offers instead: only the
//! current grant may forward a receive fd. Payloads still flow client to
//! client.

use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};

use smithay::input::Seat;
use smithay::reexports::wayland_protocols::wp::primary_selection::zv1::server::{
    zwp_primary_selection_device_manager_v1::{self as manager, ZwpPrimarySelectionDeviceManagerV1 as Manager},
    zwp_primary_selection_device_v1::{self as device, ZwpPrimarySelectionDeviceV1 as Device},
    zwp_primary_selection_source_v1::{self as source, ZwpPrimarySelectionSourceV1 as Source},
};
use smithay::reexports::wayland_server::backend::{ClientId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_data_device_manager::{self, WlDataDeviceManager};
use smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, Resource, delegate_global_dispatch,
};
use smithay::wayland::selection::data_device::{
    DataDeviceHandler, DataDeviceState, ServerDndGrabHandler, clear_data_device_selection,
    current_data_device_selection_userdata, set_data_device_focus, set_data_device_selection,
    with_source_metadata,
};
use smithay::wayland::selection::primary_selection::{
    PrimaryDeviceManagerGlobalData, PrimaryDeviceUserData, PrimarySelectionHandler,
    PrimarySelectionState, PrimarySourceUserData, clear_primary_selection,
    current_primary_selection_userdata, set_primary_focus, set_primary_selection,
};
use smithay::wayland::selection::{SelectionHandler, SelectionTarget};

use super::{State, server};

pub(super) struct Selections {
    data_device: DataDeviceState,
    primary_device: PrimarySelectionState,
    focus: Option<ClientId>,
    generation: u64,
    clipboard: Option<WlDataSource>,
    primary: Option<Source>,
    // Smithay exposes with_source_metadata only for wl_data_source.
    types: HashMap<ObjectId, Vec<String>>,
}

impl Selections {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        Self {
            data_device: DataDeviceState::new::<State>(display),
            primary_device: PrimarySelectionState::new::<State>(display),
            focus: None,
            generation: 0,
            clipboard: None,
            primary: None,
            types: HashMap::new(),
        }
    }
}

impl State {
    // Smithay 0.7 calls focus_changed on enter/replace, but not on leave
    // without a successor. Reconcile that edge outside the keyboard lock.
    pub(super) fn sync_selection_focus(&mut self) {
        if self.selections.focus.is_some()
            && (!self.keyboard_active || self.keyboard.last_enter().is_none())
        {
            self.selection_focus(None);
        }
    }

    pub(super) fn selection_focus(&mut self, surface: Option<&WlSurface>) {
        // Revoke on a window-to-panel transition even on the same socket.
        // The seat invokes this callback while holding its keyboard lock.
        let client = surface
            .filter(|surface| {
                self.keyboard_active && !self.locked() && self.desktop_surface(surface)
            })
            .and_then(Resource::client)
            .filter(|client| !server::is_locker(client));
        let focus = client.as_ref().map(Client::id);
        if self.selections.focus == focus {
            return;
        }
        if self.selections.focus.is_some() {
            // Primary explicitly withdraws the offer on blur. Neither source
            // loses ownership just because its client loses keyboard focus.
            if self.selections.primary.is_some() {
                clear_primary_selection(&self.display, &self.seat);
            }
            set_primary_focus(&self.display, &self.seat, None);
            set_data_device_focus(&self.display, &self.seat, None);
        }
        self.selections.focus = focus;
        if let Some(client) = client {
            // Replace grants while unfocused. Restoring focus first would
            // advertise the old grants immediately before their replacements.
            self.offer_clipboard();
            self.offer_primary();
            set_data_device_focus(&self.display, &self.seat, Some(client.clone()));
            set_primary_focus(&self.display, &self.seat, Some(client));
        }
    }

    // A request may follow a surface teardown in the same dispatch, before
    // the seat has settled on its next focus.
    fn selection_authorized(&self) -> bool {
        self.keyboard_active
            && self.selections.focus.is_some()
            && self
                .keyboard
                .current_focus()
                .filter(|surface| self.desktop_surface(surface))
                .and_then(|surface| surface.client())
                .as_ref()
                .map(Client::id)
                == self.selections.focus
    }

    fn selection_client(&self, client: &Client) -> bool {
        self.selections.focus.as_ref() == Some(&client.id()) && self.selection_authorized()
    }

    pub(super) fn set_clipboard(&mut self, client: &Client, source: Option<WlDataSource>) {
        if !self.selection_client(client) {
            return;
        }
        if let Some(old) = self.selections.clipboard.take()
            && Some(&old) != source.as_ref()
        {
            old.cancelled();
        }
        self.selections.clipboard = source;
        if self.selections.clipboard.is_some() {
            self.offer_clipboard();
        } else {
            clear_data_device_selection(&self.display, &self.seat);
        }
    }

    fn offer_clipboard(&mut self) {
        let Some(source) = &self.selections.clipboard else {
            return;
        };
        let types =
            with_source_metadata(source, |data| data.mime_types.clone()).expect("seat data source");
        self.selections.generation += 1;
        set_data_device_selection(&self.display, &self.seat, types, self.selections.generation);
    }

    pub(super) fn clipboard_destroyed(&mut self, source: &WlDataSource) {
        if self.selections.clipboard.as_ref() == Some(source) {
            self.selections.clipboard = None;
            clear_data_device_selection(&self.display, &self.seat);
        }
    }

    fn set_primary(&mut self, client: &Client, source: Option<Source>) {
        if !self.selection_client(client) {
            return;
        }
        if let Some(old) = self.selections.primary.take()
            && Some(&old) != source.as_ref()
        {
            old.cancelled();
        }
        self.selections.primary = source;
        if self.selections.primary.is_some() {
            self.offer_primary();
        } else {
            clear_primary_selection(&self.display, &self.seat);
        }
    }

    fn offer_primary(&mut self) {
        let Some(source) = &self.selections.primary else {
            return;
        };
        let types = self
            .selections
            .types
            .get(&source.id())
            .cloned()
            .unwrap_or_default();
        self.selections.generation += 1;
        set_primary_selection(&self.display, &self.seat, types, self.selections.generation);
    }
}

impl SelectionHandler for State {
    type SelectionUserData = u64;

    fn send_selection(
        &mut self,
        target: SelectionTarget,
        mime: String,
        fd: OwnedFd,
        seat: Seat<Self>,
        generation: &u64,
    ) {
        if !self.selection_authorized() {
            return;
        }
        // Smithay checks the requested MIME against this offer's snapshot.
        // Compare against the live grant for its target, not the other one.
        match target {
            SelectionTarget::Clipboard => {
                if current_data_device_selection_userdata(&seat).as_deref() == Some(generation)
                    && let Some(source) = &self.selections.clipboard
                {
                    source.send(mime, fd.as_fd());
                }
            }
            SelectionTarget::Primary => {
                if current_primary_selection_userdata(&seat).as_deref() == Some(generation)
                    && let Some(source) = &self.selections.primary
                {
                    source.send(mime, fd.as_fd());
                }
            }
        }
    }
}

impl DataDeviceHandler for State {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.selections.data_device
    }
}

impl ServerDndGrabHandler for State {}

impl PrimarySelectionHandler for State {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.selections.primary_device
    }
}

// Smithay registers newly bound devices but doesn't seed them if their
// client already has focus. Offer only the corresponding target on late bind.
impl Dispatch<WlDataDeviceManager, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        manager: &WlDataDeviceManager,
        request: wl_data_device_manager::Request,
        data: &(),
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let bind = matches!(
            request,
            wl_data_device_manager::Request::GetDataDevice { .. }
        );
        DataDeviceState::request(state, client, manager, request, data, display, init);
        if bind && state.selection_client(client) {
            state.offer_clipboard();
        }
    }
}

impl Dispatch<Manager, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        manager: &Manager,
        request: manager::Request,
        data: &(),
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let bind = matches!(request, manager::Request::GetDevice { .. });
        PrimarySelectionState::request(state, client, manager, request, data, display, init);
        if bind && state.selection_client(client) {
            state.offer_primary();
        }
    }
}

impl Dispatch<Device, PrimaryDeviceUserData> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        device: &Device,
        request: device::Request,
        data: &PrimaryDeviceUserData,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let device::Request::SetSelection { source, .. } = request {
            state.set_primary(client, source);
            return;
        }
        PrimarySelectionState::request(state, client, device, request, data, display, init);
    }
}

impl Dispatch<Source, PrimarySourceUserData> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        source: &Source,
        request: source::Request,
        _: &PrimarySourceUserData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let source::Request::Offer { mime_type } = request {
            state
                .selections
                .types
                .entry(source.id())
                .or_default()
                .push(mime_type);
        }
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        source: &Source,
        data: &PrimarySourceUserData,
    ) {
        state.selections.types.remove(&source.id());
        if state.selections.primary.as_ref() == Some(source) {
            state.selections.primary = None;
            clear_primary_selection(&state.display, &state.seat);
        }
        PrimarySelectionState::destroyed(state, client, source, data);
    }
}

delegate_global_dispatch!(State: [Manager: PrimaryDeviceManagerGlobalData] => PrimarySelectionState);
