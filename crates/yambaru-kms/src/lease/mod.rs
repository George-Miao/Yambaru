use std::io;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use drm::control::{self, Device, RawResourceHandle, ResourceHandles, connector, from_u32};
use rustix::fs::OFlags;
use rustix::io::Errno;

use self::recovery::Cleanup;
use crate::card::{Card, Node, Port};
use crate::modeset::{self, Route};
use crate::scanout::Scanout;

mod probe;
mod recovery;
pub(crate) use recovery::Retirements;
#[cfg(test)]
pub(super) mod tests;

pub(super) use probe::{Policy, discovery};

// Neither object IDs nor lessee IDs survive a seat generation. They can
// even be reused while the same master is alive.
fn generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .expect("lease generation exhausted")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LeaseDeviceId(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LeaseOfferId(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LeaseId(u64);

#[derive(Debug)]
pub struct LeaseOffer {
    pub id: LeaseOfferId,
    pub connector: u32,
    pub name: String,
}

pub(super) struct Offered {
    offer: LeaseOffer,
    pub route: Route,
    // An MST port can disappear independently of the DRM device. Holding
    // the sysfs inode distinguishes replacement even with the same IDs.
    pin: Rc<Node>,
    master: Rc<Node>,
    edid: Option<Vec<u8>>,
}

impl Offered {
    pub fn connector(&self) -> connector::Handle {
        from_u32(self.offer.connector).expect("DRM connector")
    }

    fn same_port(&self, name: &str, pin: &Node) -> bool {
        self.offer.name == name && self.pin.same(pin)
    }

    fn same_scanout(
        &self,
        master: &Rc<Node>,
        state: connector::State,
        blob: Option<u64>,
        read: impl FnOnce(u64) -> io::Result<Vec<u8>>,
    ) -> io::Result<bool> {
        // Under the same master a changed EDID revokes the grant, but
        // cannot transfer ownership of the current image to anyone else.
        // After VT loss a different master could have driven a new sink.
        if Rc::ptr_eq(master, &self.master) || state == connector::State::Disconnected {
            return Ok(true);
        }
        Ok(blob.map(read).transpose()? == self.edid)
    }

    pub fn owns(&self, card: &Card, edid: Option<u64>) -> io::Result<bool> {
        let port = card.get_connector(self.connector(), false)?;
        let name = port.to_string();
        let current = probe::connector_node(card, &name)?;
        Ok(self.same_port(&name, &current)
            && self.same_scanout(&card.node, port.state(), edid, |id| {
                card.get_property_blob(id)
            })?)
    }

    fn same(&self, other: &Self) -> bool {
        self.offer.connector == other.offer.connector
            && self.route == other.route
            && self.same_port(&other.offer.name, &other.pin)
            && self.edid == other.edid
    }
}

struct Grant {
    id: LeaseId,

    lessee: control::LeaseId,
    finished: Box<dyn FnOnce()>,
    outputs: Vec<Offered>,
}

/// Cached inventory for one seat master. One grant can cover several outputs.
pub struct LeaseDevice {
    id: LeaseDeviceId,
    revision: u64,
    offers: Vec<Offered>,
    grant: Option<Grant>,
}

impl LeaseDevice {
    fn new() -> Self {
        Self {
            id: LeaseDeviceId(generation()),
            revision: 0,
            offers: Vec::new(),
            grant: None,
        }
    }

    pub fn id(&self) -> LeaseDeviceId {
        self.id
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn offers(&self) -> impl Iterator<Item = &LeaseOffer> {
        self.offers.iter().map(|item| &item.offer)
    }

    pub fn active(&self, id: LeaseId) -> bool {
        self.grant.as_ref().is_some_and(|grant| grant.id == id)
    }

    fn publish(&mut self, offers: Vec<Offered>, invalidate: bool) {
        if (!invalidate || offers.is_empty())
            && self.offers.len() == offers.len()
            && self
                .offers
                .iter()
                .zip(&offers)
                .all(|(old, new)| old.same(new))
        {
            return;
        }
        self.offers = offers;
        self.revision = generation();
    }

    fn accepts(&self, device: LeaseDeviceId, ids: &[LeaseOfferId]) -> bool {
        self.id == device
            && self.grant.is_none()
            && !ids.is_empty()
            && ids.len() <= self.offers.len()
            && ids.iter().enumerate().all(|(i, id)| {
                !ids[..i].contains(id) && self.offers.iter().any(|item| item.offer.id == *id)
            })
    }

    fn grant<T>(
        &mut self,
        device: LeaseDeviceId,
        ids: &[LeaseOfferId],
        finished: impl FnOnce() + 'static,
        create: impl FnOnce(&[RawResourceHandle]) -> io::Result<(control::LeaseId, T)>,
    ) -> io::Result<(LeaseId, T)> {
        if !self.accepts(device, ids) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let mut objects = Vec::with_capacity(ids.len() * 3);
        for item in &self.offers {
            if ids.contains(&item.offer.id) {
                objects.push(item.connector().into());
                objects.push(item.route.crtc.into());
                objects.push(item.route.plane.into());
            }
        }
        let (lessee, fd) = create(&objects)?;
        let id = LeaseId(generation());
        let mut outputs = std::mem::take(&mut self.offers);
        outputs.retain(|item| ids.contains(&item.offer.id));
        self.grant = Some(Grant {
            id,
            lessee,
            finished: Box::new(finished),
            outputs,
        });
        self.revision = generation();
        Ok((id, fd))
    }

    fn release(
        &mut self,
        id: Option<LeaseId>,
        revoke: impl FnOnce(control::LeaseId) -> io::Result<()>,
    ) -> io::Result<Option<Cleanup>> {
        let Some(grant) = &self.grant else {
            return Ok(None);
        };
        if id.is_some_and(|id| id != grant.id) {
            return Ok(None);
        }
        match revoke(grant.lessee) {
            Ok(()) => {}
            // The client may already have closed its last copy.
            Err(e) if Errno::from_io_error(&e) == Some(Errno::NOENT) => {}
            Err(e) => return Err(e),
        }
        Ok(self.retire())
    }

    fn retire(&mut self) -> Option<Cleanup> {
        let grant = self.grant.take()?;
        self.revision = generation();
        // The Wayland finished event must precede even the first disable
        // or desktop modeset using one of the client's objects.
        (grant.finished)();
        Some(Cleanup(grant.outputs))
    }
}

pub(super) struct Leasing {
    pub policy: Policy,
    pub device: Option<LeaseDevice>,
    pub invalidated: bool,
    connected: Vec<connector::Handle>,
    pending: Cleanup,
    pub discoverable: bool,
}

impl Leasing {
    pub fn new(policy: Policy, card: &Card) -> Self {
        Self {
            policy,
            device: None,
            invalidated: false,
            connected: Vec::new(),
            pending: card.retired.leases.take(&card.node),
            discoverable: false,
        }
    }

    pub fn reserves(&self, connector: connector::Handle, route: Route) -> bool {
        self.pending.reserves(connector, route)
    }

    // A non-desktop plug can explain a card-wide notification without
    // requiring an unrelated desktop generation to be torn down.
    pub fn observe(&mut self, ports: &[Port]) -> bool {
        let handles = || ports.iter().map(|port| port.connector.handle());
        if self.connected.iter().copied().eq(handles()) {
            return false;
        }
        self.connected.clear();
        self.connected.extend(handles());
        self.invalidated = true;
        true
    }

    fn grant(&self) -> Option<&Grant> {
        self.device.as_ref()?.grant.as_ref()
    }

    // Revoke before allocating new desktop routes, even when the old
    // non-desktop connector is still attached. A no-op probe may retain it.
    pub fn prepare(&mut self, card: &Card, ports: &[Port], desktop: bool) -> io::Result<bool> {
        if !self.invalidated
            && !desktop
            && let Some(grant) = self.grant()
            && grant.outputs.iter().all(|output| {
                ports.iter().any(|port| {
                    port.connector.handle() == output.connector() && port.edid == output.edid
                })
            })
            && card.list_lessees()?.contains(&grant.lessee)
        {
            return Ok(false);
        }
        self.stop(card, None)
    }

    pub fn refresh(
        &mut self,
        card: &Card,
        active: &[Scanout],
        resources: &ResourceHandles,
        ports: Vec<Port>,
    ) {
        if !self.policy.enabled || self.grant().is_some() || !self.pending.0.is_empty() {
            return;
        }
        let mut offers = probe::offers(card, active, resources, ports);
        if !offers.is_empty() && !card.list_lessees().is_ok_and(|ids| ids.is_empty()) {
            offers.clear();
        }
        // An unavailable optional capability must not break login or
        // publish a global whose unauthenticated file cannot be opened.
        if !self.discoverable {
            if offers.is_empty() || discovery(card).is_err() {
                return;
            }
            self.device = Some(LeaseDevice::new());
            self.discoverable = true;
        }
        let device = self.device.as_mut().expect("discoverable device");
        device.publish(offers, std::mem::take(&mut self.invalidated));
    }

    // Only lease changes need a separate enumeration. Use cached connector
    // status, not a forced probe (which can itself generate hotplug events).
    pub fn rescan(&mut self, card: &Card, active: &[Scanout]) {
        if card.revoked() || card.detached().unwrap_or(true) {
            self.discoverable = false;
            self.device = None;
            return;
        }
        let Ok(resources) = card.resource_handles() else {
            self.discoverable = false;
            self.device = None;
            return;
        };
        let ports = resources
            .connectors()
            .iter()
            .filter_map(|&handle| {
                card.port(handle, false, self.policy)
                    .ok()
                    .flatten()
                    .filter(|port| port.non_desktop)
            })
            .collect();
        self.refresh(card, active, &resources, ports);
    }

    pub fn create(
        &mut self,
        card: &Card,
        active: &[Scanout],
        device: LeaseDeviceId,
        ids: &[LeaseOfferId],
        finished: impl FnOnce() + 'static,
    ) -> io::Result<(LeaseId, OwnedFd)> {
        if self.invalidated || !self.device.as_ref().is_some_and(|d| d.accepts(device, ids)) {
            return Err(io::ErrorKind::NotFound.into());
        }
        // Recheck the property, route, desktop reservations and seat file
        // immediately before CREATE_LEASE. A changed offer has a new key.
        self.rescan(card, active);
        self.device.as_mut().ok_or(io::ErrorKind::NotFound)?.grant(
            device,
            ids,
            finished,
            |objects| card.create_lease(objects, OFlags::CLOEXEC.bits()),
        )
    }

    fn stop(&mut self, card: &Card, id: Option<LeaseId>) -> io::Result<bool> {
        if card.revoked() {
            return Ok(false);
        }
        if let Some(device) = &mut self.device
            && let Some(cleanup) = device.release(id, |lessee| card.revoke_lease(lessee))?
        {
            self.pending = cleanup;
        }
        self.pending.reconcile(|outputs| {
            if !card.detached()? {
                modeset::clear_lease(card, outputs)?;
            }
            Ok(())
        })
    }

    pub fn retire(&mut self, card: &Card) {
        // No ioctls after a known loss of master. A failed revoke also ends
        // with the seat file, so never carry its kernel ID to the new master.
        let _ = self.stop(card, None);
        if let Some(grant) = self.device.as_mut().and_then(LeaseDevice::retire) {
            self.pending = grant;
        }
        card.retired
            .leases
            .save(&card.node, std::mem::take(&mut self.pending));
    }

    pub fn revoke(
        &mut self,
        card: &Card,
        active: &[Scanout],
        id: Option<LeaseId>,
    ) -> io::Result<()> {
        if self.stop(card, id)? {
            self.rescan(card, active);
        }
        Ok(())
    }

    pub fn changed(&mut self, card: &Card, active: &[Scanout]) -> io::Result<()> {
        if let Some(grant) = self.grant()
            && card.list_lessees()?.contains(&grant.lessee)
        {
            return Ok(());
        }
        self.revoke(card, active, None)?;
        Ok(())
    }
}
