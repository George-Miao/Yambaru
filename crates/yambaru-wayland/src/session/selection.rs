//! Smithay forwards client-backed offers straight to the source, including
//! after keyboard leave. Publish compositor-backed offers instead: only the
//! current grant may forward a receive fd. Payloads still flow client to
//! client.

mod control;

use std::collections::HashMap;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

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

use wayland_protocols::ext::data_control::v1::server::ext_data_control_source_v1::ExtDataControlSourceV1;

use super::{State, server};

pub(super) struct Selections {
    data_device: DataDeviceState,
    primary_device: PrimarySelectionState,
    focus: Option<ClientId>,
    generation: u64,
    clipboard: Option<Selection>,
    primary: Option<Selection>,
    access: Option<Box<control::Access>>,
    // Primary sources and unsealed data-control sources. Smithay exposes
    // with_source_metadata only for wl_data_source.
    types: HashMap<ObjectId, Vec<String>>,
}

// Ownership changes independently of focus. A manager's receipt names the
// former; Smithay grants a fresh application receipt for every keyboard enter.
struct Selection {
    owner: Owner,
    types: Vec<String>,
    revision: u64,
}

#[derive(PartialEq)]
enum Owner {
    Clipboard(WlDataSource),
    Primary(Source),
    Manager(ExtDataControlSourceV1),
}

impl Owner {
    fn send(&self, mime: String, fd: BorrowedFd<'_>) {
        match self {
            Self::Clipboard(source) => source.send(mime, fd),
            Self::Primary(source) => source.send(mime, fd),
            Self::Manager(source) => source.send(mime, fd),
        }
    }

    fn cancel(self) {
        match self {
            Self::Clipboard(source) => source.cancelled(),
            Self::Primary(source) => source.cancelled(),
            Self::Manager(source) => source.cancelled(),
        }
    }
}

impl Selections {
    fn current(&self, target: SelectionTarget) -> Option<&Selection> {
        match target {
            SelectionTarget::Clipboard => self.clipboard.as_ref(),
            SelectionTarget::Primary => self.primary.as_ref(),
        }
    }

    fn slot(&mut self, target: SelectionTarget) -> &mut Option<Selection> {
        match target {
            SelectionTarget::Clipboard => &mut self.clipboard,
            SelectionTarget::Primary => &mut self.primary,
        }
    }

    pub(super) fn new(display: &DisplayHandle) -> Self {
        control::install(display);
        Self {
            data_device: DataDeviceState::new::<State>(display),
            primary_device: PrimarySelectionState::new::<State>(display),
            focus: None,
            generation: 0,
            clipboard: None,
            primary: None,
            access: None,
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
            self.offer(SelectionTarget::Clipboard);
            self.offer(SelectionTarget::Primary);
            set_data_device_focus(&self.display, &self.seat, Some(client.clone()));
            set_primary_focus(&self.display, &self.seat, Some(client));
        }
    }

    // A request may follow a surface teardown in the same dispatch, before
    // the seat has settled on its next focus.
    fn selection_authorized(&self) -> bool {
        self.keyboard_active
            && !self.locked()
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
        let next = source.map(|source| {
            let types = with_source_metadata(&source, |data| data.mime_types.clone())
                .expect("seat data source");
            (Owner::Clipboard(source), types)
        });
        self.replace_selection(SelectionTarget::Clipboard, next);
    }

    pub(super) fn clipboard_destroyed(&mut self, source: &WlDataSource) {
        if matches!(self.selections.clipboard.as_ref().map(|s| &s.owner), Some(Owner::Clipboard(old)) if old == source)
        {
            self.withdraw(SelectionTarget::Clipboard);
        }
    }

    fn set_primary(&mut self, client: &Client, source: Option<Source>) {
        if !self.selection_client(client) {
            return;
        }
        let next = source.map(|source| {
            let types = self
                .selections
                .types
                .get(&source.id())
                .cloned()
                .unwrap_or_default();
            (Owner::Primary(source), types)
        });
        self.replace_selection(SelectionTarget::Primary, next);
    }

    fn replace_selection(&mut self, target: SelectionTarget, next: Option<(Owner, Vec<String>)>) {
        if let Some(old) = self.selections.slot(target).take()
            && next.as_ref().is_none_or(|(owner, _)| *owner != old.owner)
        {
            old.owner.cancel();
        }
        let Some((owner, types)) = next else {
            self.withdraw(target);
            return;
        };
        self.selections.generation += 1;
        let revision = self.selections.generation;
        *self.selections.slot(target) = Some(Selection {
            owner,
            types,
            revision,
        });
        self.offer(target);
        self.notify_manager(target);
    }

    fn withdraw(&mut self, target: SelectionTarget) {
        *self.selections.slot(target) = None;
        match target {
            SelectionTarget::Clipboard => clear_data_device_selection(&self.display, &self.seat),
            SelectionTarget::Primary => clear_primary_selection(&self.display, &self.seat),
        }
        self.notify_manager(target);
    }

    fn offer(&mut self, target: SelectionTarget) {
        let Some(current) = self.selections.current(target) else {
            return;
        };
        let types = current.types.clone();
        self.selections.generation += 1;
        let grant = self.selections.generation;
        match target {
            SelectionTarget::Clipboard => {
                set_data_device_selection(&self.display, &self.seat, types, grant)
            }
            SelectionTarget::Primary => {
                set_primary_selection(&self.display, &self.seat, types, grant)
            }
        }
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
        let grant = match target {
            SelectionTarget::Clipboard => current_data_device_selection_userdata(&seat),
            SelectionTarget::Primary => current_primary_selection_userdata(&seat),
        };
        if grant.as_deref() == Some(generation)
            && let Some(selection) = self.selections.current(target)
        {
            selection.owner.send(mime, fd.as_fd());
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
            state.offer(SelectionTarget::Clipboard);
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
            state.offer(SelectionTarget::Primary);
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
        if matches!(state.selections.primary.as_ref().map(|s| &s.owner), Some(Owner::Primary(old)) if old == source)
        {
            state.withdraw(SelectionTarget::Primary);
        }
        PrimarySelectionState::destroyed(state, client, source, data);
    }
}

delegate_global_dispatch!(State: [Manager: PrimaryDeviceManagerGlobalData] => PrimarySelectionState);
