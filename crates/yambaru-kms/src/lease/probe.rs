use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::rc::Rc;

use drm::control::{ResourceHandles, connector};
use rustix::fs::{Mode, OFlags, fstat, open};

use super::{LeaseOffer, LeaseOfferId, Offered, generation};
use crate::card::{Card, Node, Port, sysfs_device};
use crate::modeset::{Route, Usage};
use crate::scanout::Scanout;

#[derive(Clone, Copy, Default)]
pub(crate) struct Policy {
    pub enabled: bool,

    #[cfg(feature = "test-input")]
    vkms: Option<u32>,
}

impl Policy {
    #[cfg(feature = "test-input")]
    pub fn designate(&mut self, driver: Option<&str>, connector: &str) -> io::Result<()> {
        if driver != Some("vkms")
            || self.vkms.is_some()
            || std::env::var_os("YAMBARU_RENDER_KVM").as_deref() != Some(std::ffi::OsStr::new("1"))
            || std::env::var_os("YAMBARU_RENDER_VKMS").as_deref() != Some(std::ffi::OsStr::new("1"))
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.vkms = Some(virtual_id(connector).ok_or(io::ErrorKind::InvalidInput)?);
        Ok(())
    }

    // Card::probe checks the exact driver filter against DRM_VERSION before
    // handing this policy to a card. No designation exists in a normal build.
    pub fn designated(self, _connector: &connector::Info) -> bool {
        #[cfg(feature = "test-input")]
        {
            self.enabled
                && _connector.interface() == connector::Interface::Virtual
                && self.vkms == Some(_connector.interface_id())
        }
        #[cfg(not(feature = "test-input"))]
        false
    }
}

#[cfg(feature = "test-input")]
fn virtual_id(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("Virtual-")?;
    if digits.starts_with('0') || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

// Opening through procfs creates a new file description on the pinned inode.
// A dup would carry the seat owner's authority and share its event queue.
pub(crate) fn discovery(card: &Card) -> io::Result<OwnedFd> {
    if card.revoked() || card.detached()? {
        return Err(io::ErrorKind::NotConnected.into());
    }
    let fd = open(
        format!("/proc/self/fd/{}", card.as_fd().as_raw_fd()),
        OFlags::RDWR | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let owner = fstat(card)?;
    let client = fstat(&fd)?;
    if client.st_nlink == 0
        || client.st_dev != owner.st_dev
        || client.st_ino != owner.st_ino
        || client.st_rdev != owner.st_rdev
        || sysfs_device(client.st_rdev)? != card.path
        || drm_ffi::get_client(fd.as_fd(), 0)?.auth != 0
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(fd)
}

pub(super) fn connector_node(card: &Card, name: &str) -> io::Result<Rc<Node>> {
    let mut stem = card.path.file_name().expect("DRM card name").to_os_string();
    stem.push("-");
    stem.push(name);
    Node::pin(open(
        card.path.join(stem),
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?)
}

fn eligible(
    non_desktop: bool,
    idle: bool,
    interface: connector::Interface,
    has_modes: bool,
) -> bool {
    non_desktop && idle && interface != connector::Interface::Writeback && has_modes
}

pub(super) fn offers(
    card: &Card,
    active: &[Scanout],
    resources: &ResourceHandles,
    ports: Vec<Port>,
) -> Vec<Offered> {
    let mut candidates = Vec::new();
    for port in ports {
        let connector = &port.connector;
        if !eligible(
            port.non_desktop,
            connector.current_encoder().is_none(),
            connector.interface(),
            !connector.modes().is_empty(),
        ) || active
            .iter()
            .any(|head| head.link.connector.handle() == connector.handle())
        {
            continue;
        }
        let Ok(mut routes) = Route::available(card, resources, connector, Usage::Lease) else {
            continue;
        };
        routes.retain(|route| {
            card.retired.admits(&card.node, *route)
                && !active.iter().any(|head| head.route().conflicts(*route))
        });
        if !routes.is_empty() {
            candidates.push((port, routes));
        }
    }
    // Constrained connectors first, like desktop modesetting. Advertise only
    // disjoint triples so any subset is a valid single kernel transaction.
    candidates.sort_by_key(|(_, routes)| routes.len());
    let mut offers = Vec::new();
    for (port, routes) in candidates {
        if let Some(route) = spare(&offers, &routes) {
            let name = port.connector.to_string();
            let Ok(pin) = connector_node(card, &name) else {
                continue;
            };
            offers.push(Offered {
                pin,
                master: card.node.clone(),
                offer: LeaseOffer {
                    id: LeaseOfferId(generation()),
                    connector: port.connector.handle().into(),
                    name,
                },
                route,
                edid: port.edid,
            });
        }
    }
    offers
}

fn spare(offers: &[Offered], routes: &[Route]) -> Option<Route> {
    routes.iter().copied().find(|route| {
        !offers
            .iter()
            .any(|item| item.route.encoder == route.encoder || item.route.conflicts(*route))
    })
}

#[cfg(test)]
mod tests {
    use drm::control::connector::Interface;

    use super::*;
    use crate::lease::tests::offer;

    #[test]
    fn only_idle_non_desktop_outputs_with_modes_are_candidates() {
        assert!(eligible(true, true, Interface::DisplayPort, true));
        assert!(!eligible(false, true, Interface::DisplayPort, true));
        assert!(!eligible(true, false, Interface::DisplayPort, true));
        assert!(!eligible(true, true, Interface::Writeback, true));
        assert!(!eligible(true, true, Interface::DisplayPort, false));
    }

    #[test]
    fn route_selection_requires_independent_encoders_controllers_and_planes() {
        let offers = [offer(11, 12, 13)];
        let controller = offer(21, 12, 23).route;
        let plane = offer(21, 22, 13).route;
        let free = offer(21, 22, 23).route;
        let mut encoder = free;
        encoder.encoder = offers[0].route.encoder;
        assert_eq!(spare(&offers, &[controller, plane, encoder]), None);
        assert_eq!(
            spare(&offers, &[controller, plane, encoder, free]),
            Some(free)
        );
    }

    #[cfg(feature = "test-input")]
    #[test]
    fn fixture_requires_one_canonical_virtual_connector_name() {
        assert_eq!(virtual_id("Virtual-2"), Some(2));
        for name in [
            "DP-2",
            "Virtual-",
            "Virtual-0",
            "Virtual-02",
            "Virtual-+2",
            "Virtual-2 ",
            "Virtual-4294967296",
        ] {
            assert_eq!(virtual_id(name), None);
        }
    }
}
