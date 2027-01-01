//! Requests only record intent. The end of the dispatch turn decides which
//! clients and offers survived, after seat, lock and power transitions.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::fd::AsFd;
use std::time::Instant;

use wayland_protocols::wp::drm_lease::v1::server::wp_drm_lease_connector_v1::{
    self as connector, WpDrmLeaseConnectorV1 as Connector,
};
use wayland_protocols::wp::drm_lease::v1::server::wp_drm_lease_device_v1::{
    self as device, WpDrmLeaseDeviceV1 as Device,
};
use wayland_protocols::wp::drm_lease::v1::server::wp_drm_lease_request_v1::{
    self as request, Error, WpDrmLeaseRequestV1 as Request,
};
use wayland_protocols::wp::drm_lease::v1::server::wp_drm_lease_v1::{
    self as lease, WpDrmLeaseV1 as Lease,
};
use wayland_server::backend::{ClientId, GlobalId, ObjectId};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use yambaru_kms::{Display, LeaseDevice, LeaseDeviceId, LeaseId, LeaseOfferId};

use super::render::Retired;
use super::{State, server};

#[derive(Default)]
pub(super) struct Leases {
    global: Option<Global>,
    dirty: bool,

    // Withdrawing for lock or standby need not change any KMS object. An
    // offer from before that boundary must still be refused after resume.
    epoch: u64,

    requests: HashMap<Request, Selection>,
    pending: VecDeque<Submission>,
    active: Option<(Lease, LeaseId)>,
}

struct Global {
    id: GlobalId,
    device: LeaseDeviceId,
    revision: Option<u64>,
    bindings: Vec<Binding>,
}

enum Stream {
    Waiting,
    Initial,
    Ready,
}

struct Binding {
    device: Device,
    stream: Stream,
    connectors: Vec<(LeaseOfferId, Connector)>,
}

struct Origin {
    binding: ObjectId,
    device: LeaseDeviceId,
}

struct Offer {
    binding: ObjectId,
    id: LeaseOfferId,
    epoch: u64,
}

struct Selection {
    epoch: u64,
    offers: Vec<LeaseOfferId>,
    // Only mixed, necessarily stale submissions allocate the extra list.
    other: Vec<(u64, LeaseOfferId)>,
}

impl Selection {
    fn add(&mut self, offer: &Offer) -> Result<(), Error> {
        if self.epoch != offer.epoch {
            // Even invalid selections must reject the same Wayland offer
            // twice. A replacement can have the same KMS key as its parent.
            let key = (offer.epoch, offer.id);
            if self.other.contains(&key) {
                return Err(Error::DuplicateConnector);
            }
            self.other.push(key);
        } else if self.offers.contains(&offer.id) {
            return Err(Error::DuplicateConnector);
        } else {
            self.offers.push(offer.id);
        }
        Ok(())
    }
}

struct Submission {
    lease: Lease,
    device: LeaseDeviceId,
    selection: Selection,
}

impl Leases {
    pub(super) fn sync(
        &mut self,
        display: &DisplayHandle,
        kms: &mut Display,
        allowed: bool,
        retired: &mut Retired,
    ) -> io::Result<()> {
        let current = kms.lease_device();
        let unchanged = match (&self.global, current) {
            (None, _) => !allowed || current.is_none(),
            (Some(global), Some(device)) => {
                global.device == device.id()
                    && global.revision == allowed.then(|| device.revision())
            }
            (Some(_), None) => false,
        };
        if unchanged && !self.dirty && self.pending.is_empty() && (allowed || self.active.is_none())
        {
            return Ok(());
        }

        if let Some((_, id)) = self
            .active
            .take_if(|(lease, _)| !allowed || !lease.is_alive())
        {
            kms.revoke_lease(id)?;
        }
        // An existing device can accept new binds under lock. Send only a
        // fresh, unprivileged discovery file and an empty initial batch.
        if let Some(global) = &mut self.global
            && kms
                .lease_device()
                .is_some_and(|device| device.id() == global.device)
        {
            for binding in &mut global.bindings {
                if matches!(binding.stream, Stream::Waiting) && binding.device.is_alive() {
                    let Ok(fd) = kms.lease_fd(global.device) else {
                        // Reopening failed. KMS has withdrawn this generation.
                        break;
                    };
                    binding.device.drm_fd(fd.as_fd());
                    binding.stream = Stream::Initial;
                }
            }
        }
        while let Some(submission) = self.pending.pop_front() {
            self.submit(kms, allowed, submission)?;
        }

        let current = kms.lease_device();
        if let Some(device) = current {
            self.active.take_if(|(_, id)| !device.active(*id));
        }
        if let Some(global) = &mut self.global {
            let same = current.filter(|device| device.id() == global.device);
            let visible = same.filter(|_| allowed);
            if global.revision.is_some() && visible.is_none() {
                self.epoch += 1;
            }
            global.revision = visible.map(LeaseDevice::revision);
            global
                .bindings
                .retain_mut(|binding| binding.update(display, visible, self.epoch));
            if same.is_none() {
                retired.withdraw(display, global.id.clone(), Instant::now());
                self.global = None;
            }
        }
        if self.global.is_none()
            && allowed
            && let Some(device) = current
        {
            self.global = Some(Global {
                id: display.create_global::<State, Device, _>(1, device.id()),
                device: device.id(),
                revision: Some(device.revision()),
                bindings: Vec::new(),
            });
        }
        self.dirty = false;
        Ok(())
    }

    fn submit(
        &mut self,
        kms: &mut Display,
        allowed: bool,
        submission: Submission,
    ) -> io::Result<()> {
        let Submission {
            lease,
            device,
            selection,
        } = submission;
        if !lease.client().as_ref().is_some_and(server::is_ordinary) {
            return Ok(());
        }
        if !allowed || selection.epoch != self.epoch || !selection.other.is_empty() {
            lease.finished();
            return Ok(());
        }
        // KMS validates the device and the entire set of offer generations
        // together, including conflicts with earlier submissions this turn.
        let notification = lease.clone();
        let Ok((id, fd)) = kms.create_lease(device, &selection.offers, move || {
            if notification.is_alive() {
                notification.finished();
            }
        }) else {
            lease.finished();
            return Ok(());
        };
        let sent = lease.send_event(lease::Event::LeaseFd {
            leased_fd: fd.as_fd(),
        });
        if sent.is_err() {
            kms.revoke_lease(id)?;
        } else {
            self.active = Some((lease, id));
        }
        Ok(())
    }
}

impl Binding {
    fn update(
        &mut self,
        display: &DisplayHandle,
        visible: Option<&LeaseDevice>,
        epoch: u64,
    ) -> bool {
        let client = self.device.client();
        let mut changed = matches!(self.stream, Stream::Initial);
        self.connectors.retain(|(id, connector)| {
            if visible.is_some_and(|device| device.offers().any(|offer| offer.id == *id)) {
                // Don't send the same offer again if the client discarded it.
                return client.is_some() || connector.is_alive();
            }
            if connector.is_alive() {
                connector.withdrawn();
                changed = true;
            }
            false
        });
        let Some(client) = client else {
            // Release ends only the device stream. Outstanding connectors
            // still receive withdrawals, and requests keep their selections.
            return !self.connectors.is_empty();
        };
        if let Some(device) = visible {
            for offer in device.offers() {
                if self.connectors.iter().any(|(id, _)| *id == offer.id) {
                    continue;
                }
                let data = Offer {
                    binding: self.device.id(),
                    id: offer.id,
                    epoch,
                };
                let Ok(connector) = client.create_resource::<Connector, _, State>(display, 1, data)
                else {
                    return false;
                };
                self.device.connector(&connector);
                connector.name(offer.name.clone());
                connector.description(format!("Non-desktop connector {}", offer.name));
                connector.connector_id(offer.connector);
                connector.done();
                self.connectors.push((offer.id, connector));
                changed = true;
            }
        }
        if changed {
            self.device.done();
            self.stream = Stream::Ready;
        }
        true
    }
}

impl GlobalDispatch<Device, LeaseDeviceId> for State {
    fn can_view(client: Client, _: &LeaseDeviceId) -> bool {
        server::is_ordinary(&client)
    }

    // A dynamic global's numeric name is not a capability. With system
    // libwayland an existing registry can learn it before the backend knows
    // the filter. Check the role on bind and again at submission.
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        client: &Client,
        id: New<Device>,
        device: &LeaseDeviceId,
        init: &mut DataInit<'_, Self>,
    ) {
        if !server::is_ordinary(client) {
            init.post_error(id, 0u32, "DRM leasing is unavailable to this client");
            return;
        }
        let resource = init.init(id, *device);
        // A bind racing global_remove gets an inert but releasable device.
        if let Some(global) = &mut state.leases.global
            && global.device == *device
        {
            global.bindings.push(Binding {
                device: resource,
                stream: Stream::Waiting,
                connectors: Vec::new(),
            });
            state.leases.dirty = true;
        }
    }
}

impl Dispatch<Device, LeaseDeviceId> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        resource: &Device,
        request: device::Request,
        device: &LeaseDeviceId,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            device::Request::CreateLeaseRequest { id } => {
                init.init(
                    id,
                    Origin {
                        binding: resource.id(),
                        device: *device,
                    },
                );
            }
            device::Request::Release => resource.released(),
            _ => unreachable!("only version 1 is advertised"),
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, _: &Device, _: &LeaseDeviceId) {
        state.leases.dirty = true;
    }
}

impl Dispatch<Connector, Offer> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Connector,
        _: connector::Request,
        _: &Offer,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // Only destroy. A selection already owns its offer IDs.
    }

    fn destroyed(state: &mut Self, _: ClientId, _: &Connector, _: &Offer) {
        state.leases.dirty = true;
    }
}

impl Dispatch<Request, Origin> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &Request,
        request: request::Request,
        origin: &Origin,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let leases = &mut state.leases;
        match request {
            request::Request::RequestConnector { connector } => {
                let offer = connector
                    .data::<Offer>()
                    .expect("server-created lease connector");
                if offer.binding != origin.binding {
                    resource.post_error(
                        Error::WrongDevice,
                        "connector belongs to another lease device",
                    );
                    return;
                }
                let selection =
                    leases
                        .requests
                        .entry(resource.clone())
                        .or_insert_with(|| Selection {
                            epoch: offer.epoch,
                            offers: Vec::new(),
                            other: Vec::new(),
                        });
                if let Err(error) = selection.add(offer) {
                    resource.post_error(error, "connector requested twice");
                }
            }
            request::Request::Submit { id } => {
                let lease = init.init(id, ());
                let Some(selection) = leases.requests.remove(resource) else {
                    resource.post_error(Error::EmptyLease, "lease requires at least one connector");
                    return;
                };
                leases.pending.push_back(Submission {
                    lease,
                    device: origin.device,
                    selection,
                });
            }
            _ => unreachable!("only version 1 is advertised"),
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, request: &Request, _: &Origin) {
        state.leases.requests.remove(request);
    }
}

impl Dispatch<Lease, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Lease,
        _: lease::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // Only destroy. Disconnect takes the same path.
    }

    fn destroyed(state: &mut Self, _: ClientId, _: &Lease, _: &()) {
        state.leases.dirty = true;
    }
}
