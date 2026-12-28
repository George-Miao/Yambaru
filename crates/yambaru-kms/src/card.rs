use std::ffi::OsStr;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use drm::control::{Device as ControlDevice, Mode, ModeFlags, ModeTypeFlags, connector};
use drm::node::{self, NodeType};
use drm::{ClientCapability, Device, DriverCapability};
use rustix::fs::{Dev, FileType, Mode as FileMode, OFlags, fstat, major, minor, open};
use rustix::io::Errno;

use crate::heads::Heads;
use crate::{Devices, Event};

pub(super) struct Card {
    fd: OwnedFd,
    devices: Devices,
    pub path: PathBuf,
}

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl Device for Card {}
impl ControlDevice for Card {}

impl Drop for Card {
    fn drop(&mut self) {
        let _ = self.devices.release(self.as_fd());
    }
}

fn primary(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|s| s.strip_prefix("card"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn candidates(seat: &str, filter: Option<&str>) -> io::Result<Vec<udev::Device>> {
    let mut enumerator = udev::Enumerator::new()?;
    enumerator.match_subsystem("drm")?;
    let mut cards = Vec::new();
    for device in enumerator.scan_devices()? {
        if !primary(device.sysname())
            || device
                .property_value("ID_SEAT")
                .unwrap_or(OsStr::new("seat0"))
                != seat
        {
            continue;
        }
        // VKMS uses a faux device on recent kernels, not necessarily a bound
        // driver symlink. Never take the VM's unrelated console GPU to probe
        // it.
        if filter == Some("vkms")
            && !device.parent().is_some_and(|parent| {
                parent.driver() == Some(OsStr::new("vkms"))
                    || parent.sysname().as_encoded_bytes().starts_with(b"vkms")
                    // Configfs names a VKMS faux device after the user-selected
                    // instance, not the driver. Verify DRM_VERSION below.
                    || parent.subsystem() == Some(OsStr::new("faux"))
            })
        {
            continue;
        }
        cards.push(device);
    }
    cards.sort_by_cached_key(|device| {
        !device
            .parent()
            .is_some_and(|p| p.attribute_value("boot_vga") == Some(OsStr::new("1")))
    });
    Ok(cards)
}

pub(super) fn gone(error: &io::Error) -> bool {
    matches!(
        Errno::from_io_error(error),
        Some(Errno::NODEV | Errno::NOENT | Errno::NXIO)
    )
}

pub(super) struct Primary {
    path: PathBuf,
    dev: Dev,
}

impl Primary {
    fn matches(&self, path: &Path, dev: Option<Dev>) -> bool {
        self.path == path && Some(self.dev) == dev
    }
}

pub(super) fn connect(
    devices: &Devices,
    filter: Option<&str>,
    primary: Option<&Primary>,
    events: &mut Vec<Event>,
) -> io::Result<Option<Heads>> {
    select(
        candidates(devices.name(), filter)?
            .iter()
            .filter(|device| {
                primary.is_none_or(|pin| pin.matches(device.syspath(), device.devnum()))
            })
            .map(|device| Card::probe(devices, filter, device, events)),
    )
}

// A failing connector (or card) must not hide a later usable output. Keep
// the first actionable failure in case every candidate is unusable.
fn select<T>(candidates: impl Iterator<Item = io::Result<Option<T>>>) -> io::Result<Option<T>> {
    let mut failure = None;
    for candidate in candidates {
        match candidate {
            Ok(Some(output)) => return Ok(Some(output)),
            Ok(None) => {}
            Err(e) if gone(&e) => {}
            Err(e) => {
                failure.get_or_insert(e);
            }
        }
    }
    match failure {
        Some(e) => Err(e),
        None => Ok(None),
    }
}

impl Card {
    fn probe(
        devices: &Devices,
        filter: Option<&str>,
        device: &udev::Device,
        events: &mut Vec<Event>,
    ) -> io::Result<Option<Heads>> {
        let Some(node) = device.devnode() else {
            return Ok(None);
        };
        let card = Rc::new(Self {
            fd: devices.acquire(node, OFlags::NONBLOCK)?,
            devices: devices.clone(),
            path: device.syspath().to_owned(),
        });
        // Enumeration predates the seat open. A replacement can reuse both
        // /dev/dri/cardN and its dev_t. Bind this fd to the selected sysfs
        // device before issuing any DRM ioctl on it.
        let stat = fstat(&card)?;
        if stat.st_nlink == 0 || Some(stat.st_rdev) != device.devnum() {
            return Ok(None);
        }
        if FileType::from_raw_mode(stat.st_mode) != FileType::CharacterDevice {
            return Err(io::ErrorKind::InvalidData.into());
        }
        match sysfs_device(stat.st_rdev) {
            Ok(path) if path != card.path => return Ok(None),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
        let driver =
            card.get_driver()?.name.into_string().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid DRM driver name")
            })?;
        if filter.is_some_and(|wanted| wanted != driver) {
            return Ok(None);
        }
        card.set_client_capability(ClientCapability::Atomic, true)?;
        for capability in [
            DriverCapability::DumbBuffer,
            DriverCapability::CRTCInVBlankEvent,
            DriverCapability::MonotonicTimestamp,
        ] {
            if card.get_driver_capability(capability)? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("{driver} lacks {capability:?}"),
                ));
            }
        }
        let nodes = Nodes {
            primary: stat.st_rdev,
            timeline: timeline(&card)?,
        };
        Heads::probe(card, driver, nodes, events)
    }

    // During unregister GETRESOURCES can still report live-looking links on
    // the deleted node. Check the seat fd's inode, not a reusable card name.
    pub fn detached(&self) -> io::Result<bool> {
        Ok(fstat(self)?.st_nlink == 0)
    }

    pub fn lost(&self, error: &io::Error) -> bool {
        gone(error)
            || (error.kind() == io::ErrorKind::PermissionDenied
                && matches!(self.detached(), Ok(true)))
    }

    pub fn link(&self, driver: &str, handle: connector::Handle) -> io::Result<Option<Link>> {
        let connector = self.get_connector(handle, true)?;
        if connector.state() != connector::State::Connected {
            return Ok(None);
        }
        let mut edid = None;
        for (id, value) in self.get_properties(handle)? {
            if value != 0 {
                match self.get_property(id)?.name().to_bytes() {
                    b"non-desktop" => return Ok(None),
                    b"EDID" => edid = Some(self.get_property_blob(value)?),
                    _ => {}
                }
            }
        }
        let Some(mode) = choose_mode(driver, connector.modes()) else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("no usable SDR timing on {driver} {connector}"),
            ));
        };
        Ok(Some(Link {
            driver: driver.to_owned(),
            connector,
            edid,
            mode,
        }))
    }
}

pub(super) struct Nodes {
    primary: Dev,
    pub timeline: bool,
}

fn sysfs_device(dev: Dev) -> io::Result<PathBuf> {
    std::fs::canonicalize(format!("/sys/dev/char/{}:{}", major(dev), minor(dev)))
}

impl Nodes {
    pub fn pin(&self, card: &Card) -> Primary {
        Primary {
            path: card.path.clone(),
            dev: self.primary,
        }
    }

    pub fn primary(&self) -> (u32, u32) {
        (major(self.primary), minor(self.primary))
    }

    pub fn open_render(&self, card: &Card) -> io::Result<Option<OwnedFd>> {
        if !self.timeline {
            return Ok(None);
        }
        let path = match node::dev_path(self.primary, NodeType::Render) {
            Ok(path) => path,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let fd = open(
            &path,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            FileMode::empty(),
        )?;
        // Check the kernel's reverse mapping *after* open: a hotplug can
        // change the path's device while the renderer is being bound.
        let stat = fstat(&fd)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::CharacterDevice {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let actual = stat.st_rdev;
        let sysfs = sysfs_device(actual)?;
        if !render_sibling(&card.path, self.primary, &path, &sysfs, actual) {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(timeline(&fd)?.then_some(fd))
    }
}

// DRM dynamically allocates both primary and render minors above 191.
// The sysfs name, not a bit range of the minor, identifies the node type.
fn render_sibling(card: &Path, primary: Dev, path: &Path, sysfs: &Path, actual: Dev) -> bool {
    major(actual) == major(primary)
        && actual != primary
        && sysfs.parent() == card.parent()
        && sysfs.file_name() == path.file_name()
        && sysfs
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(|name| name.strip_prefix("renderD"))
            .and_then(|number| number.parse::<u32>().ok())
            == Some(minor(actual))
}

fn timeline(fd: &impl AsFd) -> io::Result<bool> {
    for capability in [DriverCapability::SyncObj, DriverCapability::TimelineSyncObj] {
        match drm_ffi::get_capability(fd.as_fd(), capability as u64) {
            Ok(cap) if cap.value != 0 => {}
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => return Ok(false),
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

pub(super) struct Link {
    pub driver: String,
    pub connector: connector::Info,
    pub edid: Option<Vec<u8>>,
    pub mode: Mode,
}

impl Link {
    pub fn matches(&self, link: &Self) -> bool {
        // Connector object ids can survive a monitor swap. Conversely, a
        // connector's full mode list and current encoder can change on modeset.
        link.connector.handle() == self.connector.handle()
            && link.connector.interface() == self.connector.interface()
            && link.connector.interface_id() == self.connector.interface_id()
            && link.edid == self.edid
            && link.mode == self.mode
    }
}

fn choose_mode(driver: &str, modes: &[Mode]) -> Option<Mode> {
    let mut usable = modes.iter().copied().filter(|mode| {
        !mode
            .flags()
            .intersects(ModeFlags::INTERLACE | ModeFlags::DBLSCAN)
            && mode.vscan() <= 1
            && refresh(*mode) != 0
    });
    if driver == "vkms" {
        return usable.find(|mode| mode.size() == (1280, 720) && refresh(*mode) == 60_000);
    }
    usable.min_by_key(|mode| !mode.mode_type().contains(ModeTypeFlags::PREFERRED))
}

pub(super) fn refresh(mode: Mode) -> u32 {
    let total = u64::from(mode.hsync().2) * u64::from(mode.vsync().2);
    if total == 0 {
        return 0;
    }
    ((u64::from(mode.clock()) * 1_000_000 + total / 2) / total) as u32
}

#[cfg(test)]
mod tests {
    use drm_ffi::drm_mode_modeinfo;

    use super::*;

    #[test]
    fn primary_affinity_does_not_follow_a_reused_minor_or_a_renumbered_device() {
        use rustix::fs::makedev;

        let path = Path::new("/sys/devices/gpu/drm/card1");
        let dev = makedev(226, 1);
        let pin = Primary {
            path: path.to_owned(),
            dev,
        };
        assert!(pin.matches(path, Some(dev)));
        assert!(!pin.matches(Path::new("/sys/devices/other/drm/card1"), Some(dev)));
        assert!(!pin.matches(path, Some(makedev(226, 2))));
        assert!(!pin.matches(path, None));
    }

    #[test]
    fn render_identity_requires_the_opened_sibling_even_for_dynamic_minors() {
        use rustix::fs::makedev;

        let card = Path::new("/sys/devices/gpu/drm/card192");
        let primary = makedev(226, 192);
        let check = |path: &str, sysfs: &str, minor| {
            render_sibling(
                card,
                primary,
                Path::new(path),
                Path::new(sysfs),
                makedev(226, minor),
            )
        };
        let path = "/dev/dri/renderD197";
        let sibling = "/sys/devices/gpu/drm/renderD197";
        assert!(check(path, sibling, 197));
        assert!(!check(path, sibling, 198));
        assert!(!check(path, "/sys/devices/other/drm/renderD197", 197));
        assert!(!check(path, "/sys/devices/gpu/drm/renderD198", 198));
        assert!(!check(
            "/dev/dri/card197",
            "/sys/devices/gpu/drm/card197",
            197
        ));
        assert!(check(
            "/dev/dri/renderD128",
            "/sys/devices/gpu/drm/renderD128",
            128
        ));
    }

    #[test]
    fn fixed_vkms_timing_overrides_native_preference_not_driver_identity() {
        let timing = drm_mode_modeinfo {
            hdisplay: 1280,
            vdisplay: 720,
            htotal: 1650,
            vtotal: 750,
            clock: 74_250,
            ..Default::default()
        };
        let preferred = Mode::from(drm_mode_modeinfo {
            hdisplay: 1920,
            vdisplay: 1080,
            htotal: 2200,
            vtotal: 1125,
            clock: 148_352,
            type_: ModeTypeFlags::PREFERRED.bits(),
            ..Default::default()
        });
        let interlaced = Mode::from(drm_mode_modeinfo {
            flags: ModeFlags::INTERLACE.bits(),
            ..timing
        });
        let modes = [interlaced, Mode::from(timing), preferred];
        assert_eq!(choose_mode("vkms", &modes), Some(Mode::from(timing)));
        assert_eq!(choose_mode("amdgpu", &modes), Some(preferred));
        assert_eq!(refresh(preferred), 59_940);
        assert_eq!(choose_mode("vkms", &[preferred, interlaced]), None);
    }

    #[test]
    fn unsupported_timing_cannot_hide_a_later_usable_connector() {
        let probe = |other| {
            select([Err(io::ErrorKind::Unsupported.into()), Ok(None), Ok(other)].into_iter())
        };
        assert_eq!(probe(Some("DP-2")).unwrap(), Some("DP-2"));
        assert_eq!(probe(None).unwrap_err().kind(), io::ErrorKind::Unsupported);
    }

    #[test]
    fn udev_connectors_and_render_nodes_are_not_primary_nodes() {
        assert!(primary(OsStr::new("card11")));
        for name in ["card", "card0-HDMI-A-1", "renderD128", "controlD64"] {
            assert!(!primary(OsStr::new(name)));
        }
    }
}
