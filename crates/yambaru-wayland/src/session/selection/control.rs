//! The login command gets one private connection. Its offers follow changes
//! of ownership, not ordinary keyboard focus. A lock withdraws both channels
//! without destroying the applications' selections or caching any content.

use std::io;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use smithay::input::Seat;
use smithay::wayland::selection::SelectionTarget as Target;
use wayland_protocols::ext::data_control::v1::server::ext_data_control_device_v1::{
    self as device, ExtDataControlDeviceV1 as Device,
};
use wayland_protocols::ext::data_control::v1::server::ext_data_control_manager_v1::{
    self as manager, ExtDataControlManagerV1 as Manager,
};
use wayland_protocols::ext::data_control::v1::server::ext_data_control_offer_v1::{
    self as offer, ExtDataControlOfferV1 as Offer,
};
use wayland_protocols::ext::data_control::v1::server::ext_data_control_source_v1::{
    self as source, ExtDataControlSourceV1 as Source,
};
use wayland_server::backend::{ClientId, DisconnectReason};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use super::{Owner, Selection, State, server};
use crate::session::Session;

const CHANNELS: [Target; 2] = [Target::Clipboard, Target::Primary];

pub(super) struct Access {
    client: Client,
    devices: Vec<Device>,
    open: bool,
    epoch: u64,
}

struct Grant {
    device: Device,
    target: Target,
    epoch: u64,
    revision: u64,
}

// A queued source from a previous unlocked interval cannot replace the
// current selection, even if it was never set before the interruption.
struct Created(Option<u64>);

pub(super) fn install(display: &DisplayHandle) {
    display.create_global::<State, Manager, _>(1, ());
}

impl Session {
    /// Admit one private login socket, never an existing desktop client.
    /// This grants background access to clipboard and primary selection.
    pub fn admit_clipboard_manager(&mut self, stream: UnixStream) -> io::Result<()> {
        let state = &mut self.state;
        if !state.desktop() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        if state.locked() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if state.selections.access.is_some() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        if !stream.local_addr()?.is_unnamed() || !stream.peer_addr()?.is_unnamed() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a private clipboard socketpair",
            ));
        }
        let client = state
            .display
            .insert_client(stream, Arc::new(server::Client::clipboard()))?;
        state.selections.access = Some(Box::new(Access {
            client,
            devices: Vec::new(),
            open: state.control_available(),
            epoch: 0,
        }));
        Ok(())
    }

    /// The direct child is gone. Do not let an inherited descriptor keep
    /// the grant or leave a dead provider advertised to applications.
    pub fn clipboard_manager_exited(&mut self) {
        let state = &mut self.state;
        if let Some(access) = state.selections.access.take() {
            for target in CHANNELS {
                if matches!(
                    state.selections.current(target).map(|s| &s.owner),
                    Some(Owner::Manager(_))
                ) {
                    state.withdraw(target);
                }
            }
            state
                .display
                .backend_handle()
                .kill_client(access.client.id(), DisconnectReason::ConnectionClosed);
        }
    }
}

impl State {
    fn control_available(&self) -> bool {
        self.keyboard_active
            && !self.locked()
            && self
                .heads
                .iter()
                .any(|head| self.workspace_status(head.id).is_some())
    }

    fn manager_epoch(&self) -> Option<u64> {
        let access = self.selections.access.as_ref()?;
        (access.open && self.control_available()).then_some(access.epoch)
    }

    pub(in crate::session) fn sync_data_control(&mut self) {
        let Some(access) = &self.selections.access else {
            return;
        };
        let open = self.control_available();
        if open == access.open {
            return;
        }
        let access = self.selections.access.as_mut().unwrap();
        access.open = open;
        access.epoch += 1;
        for target in CHANNELS {
            self.broadcast(target);
        }
    }

    pub(super) fn notify_manager(&self, target: Target) {
        if self.manager_epoch().is_some() {
            self.broadcast(target);
        }
    }

    fn broadcast(&self, target: Target) {
        if let Some(access) = &self.selections.access {
            for device in &access.devices {
                self.advertise(device, target);
            }
        }
    }

    fn advertise(&self, device: &Device, target: Target) {
        let Some(client) = device.client() else {
            return;
        };
        let offer = if let Some(epoch) = self.manager_epoch()
            && let Some(selection) = self.selections.current(target)
        {
            let grant = Grant {
                device: device.clone(),
                target,
                epoch,
                revision: selection.revision,
            };
            let Ok(offer) = client.create_resource::<Offer, _, Self>(&self.display, 1, grant)
            else {
                return;
            };
            device.data_offer(&offer);
            for mime in &selection.types {
                offer.offer(mime.clone());
            }
            Some(offer)
        } else {
            None
        };
        match target {
            Target::Clipboard => device.selection(offer.as_ref()),
            Target::Primary => device.primary_selection(offer.as_ref()),
        }
    }

    fn manage(&mut self, device: &Device, target: Target, source: Option<Source>) {
        let Some(source) = source else {
            if self.manager_epoch().is_some() {
                self.replace_selection(target, None);
            }
            return;
        };
        // Removing the MIME list seals the source across both channels,
        // even after it is cancelled, superseded or refused during lock.
        let Some(types) = self.selections.types.remove(&source.id()) else {
            device.post_error(
                device::Error::UsedSource,
                "data control source already used",
            );
            return;
        };
        if let Some(epoch) = self.manager_epoch()
            && source.data::<Created>().unwrap().0 == Some(epoch)
        {
            self.replace_selection(target, Some((Owner::Manager(source), types)));
        } else {
            source.cancelled();
        }
    }
}

impl GlobalDispatch<Manager, ()> for State {
    fn can_view(client: Client, _: &()) -> bool {
        server::is_clipboard(&client)
    }

    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        client: &Client,
        id: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        if state
            .selections
            .access
            .as_ref()
            .is_some_and(|a| a.client == *client)
            && server::is_clipboard(client)
        {
            init.init(id, ());
        } else {
            init.post_error(id, 0u32, "data control is private");
        }
    }
}

impl Dispatch<Manager, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &Manager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::GetDataDevice { id, seat } => {
                let device = init.init(id, ());
                if Seat::<Self>::from_resource(&seat).as_ref() != Some(&state.seat) {
                    device.finished();
                    return;
                }
                for target in CHANNELS {
                    state.advertise(&device, target);
                }
                state
                    .selections
                    .access
                    .as_mut()
                    .unwrap()
                    .devices
                    .push(device);
            }
            manager::Request::CreateDataSource { id } => {
                let source = init.init(id, Created(state.manager_epoch()));
                state.selections.types.insert(source.id(), Vec::new());
            }
            manager::Request::Destroy => (),
            _ => unreachable!(),
        }
    }
}

impl Dispatch<Device, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        device: &Device,
        request: device::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if !state
            .selections
            .access
            .as_ref()
            .is_some_and(|a| a.devices.contains(device))
        {
            return;
        }
        match request {
            device::Request::SetSelection { source } => {
                state.manage(device, Target::Clipboard, source)
            }
            device::Request::SetPrimarySelection { source } => {
                state.manage(device, Target::Primary, source)
            }
            device::Request::Destroy => (),
            _ => unreachable!(),
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, device: &Device, _: &()) {
        if let Some(access) = &mut state.selections.access {
            access.devices.retain(|d| d != device);
        }
    }
}

impl Dispatch<Source, Created> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        source: &Source,
        request: source::Request,
        _: &Created,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let source::Request::Offer { mime_type } = request {
            if let Some(types) = state.selections.types.get_mut(&source.id()) {
                types.push(mime_type);
            } else {
                source.post_error(source::Error::InvalidOffer, "offer after selection");
            }
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, source: &Source, _: &Created) {
        state.selections.types.remove(&source.id());
        for target in CHANNELS {
            if matches!(state.selections.current(target).map(|s| &s.owner), Some(Owner::Manager(owner)) if owner == source)
            {
                state.withdraw(target);
            }
        }
    }
}

impl Dispatch<Offer, Grant> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &Offer,
        request: offer::Request,
        grant: &Grant,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let offer::Request::Receive { mime_type, fd } = request
            && grant.device.is_alive()
            && state.manager_epoch() == Some(grant.epoch)
            && let Some(Selection {
                revision,
                owner,
                types,
            }) = state.selections.current(grant.target)
            && *revision == grant.revision
            && types.contains(&mime_type)
        {
            owner.send(mime_type, fd.as_fd());
        }
    }
}
