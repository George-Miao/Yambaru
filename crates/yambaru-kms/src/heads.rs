use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::rc::Rc;
use std::task::{Context, Poll};
use std::time::Duration;

use compio::runtime::fd::PollFd;
use drm::control::{Device, PageFlipEvent, connector, from_u32};
use drm_ffi::{DRM_EVENT_FLIP_COMPLETE, drm_event, drm_event_vblank};
use rustix::io::{Errno, read};

use crate::atomic::Request;
use crate::card::{self, Card, Node, Nodes};
use crate::display::Change;
use crate::gbm::Allocator;
use crate::lease::{Leasing, Policy};
use crate::modeset::{Route, Usage};
use crate::scanout::{DirectFailure, DirectSource, PresentError, Retired, Scanout, denied};
use crate::timing::Preferences;
use crate::{Admission, Encoding, Event, FlipMode, OutputId, ScanoutBuffer};

/// One open file description, hence one kernel event queue, across all
/// connectors. Drop scanouts before the watch and the seat's master fd.
pub(super) struct Heads {
    pub active: Vec<Scanout>,
    watch: PollFd<OwnedFd>,
    pub card: Rc<Card>,
    pub leases: Leasing,
    driver: String,
    unsupported: Vec<connector::Handle>,
    recovery: Recovery,
    nodes: Nodes,
    allocator: Option<Allocator>,
    cookie: u64,
    power: Power,
}

// A refresh or signal recovery must not take down the seat if the replacement
// black modeset also fails. Keep the card watch, not a phantom output. A
// property notification alone must not trigger another modeset on that link.
#[derive(Default)]
struct Recovery {
    parked: Vec<Parked>,
}

struct Parked {
    id: connector::Handle,
    name: String,
    retry: bool,
}

impl Recovery {
    fn park(&mut self, id: connector::Handle, name: String) {
        self.parked.push(Parked {
            id,
            name,
            retry: false,
        });
    }

    fn observe(&mut self, mut classify: impl FnMut(u32, &str) -> Change) -> Change {
        let mut change = Change::Probe;
        for link in &mut self.parked {
            match classify(link.id.into(), &link.name) {
                Change::Retire => link.retry = true,
                // Wait for the topology snapshot before deciding which
                // links this card-wide event actually implicates.
                Change::Hotplug => change = Change::Hotplug,
                _ => {}
            }
        }
        change
    }

    fn reconcile(&mut self, change: Change, unchanged: impl FnOnce() -> bool) -> bool {
        let ambiguous = change == Change::Ambiguous || (change == Change::Hotplug && unchanged());
        if ambiguous {
            for link in &mut self.parked {
                link.retry = true;
            }
        }
        ambiguous
    }

    fn waiting(&self, id: connector::Handle) -> bool {
        self.parked.iter().any(|link| link.id == id && !link.retry)
    }

    fn start<T>(
        &mut self,
        id: connector::Handle,
        restoring: Option<String>,
        attempt: impl FnOnce() -> io::Result<T>,
        lost: impl FnOnce(&io::Error) -> bool,
    ) -> io::Result<Option<T>> {
        let parked = self.parked.iter().position(|link| link.id == id);
        if let Some(index) = parked
            && !std::mem::take(&mut self.parked[index].retry)
        {
            return Ok(None);
        }
        match attempt() {
            Ok(head) => {
                if let Some(index) = parked {
                    self.parked.swap_remove(index);
                }
                Ok(Some(head))
            }
            Err(e) if lost(&e) || denied(&e) => Err(e),
            Err(_) if parked.is_some() => Ok(None),
            Err(e) => match restoring {
                Some(name) => {
                    self.park(id, name);
                    Ok(None)
                }
                None => Err(e),
            },
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Power {
    On,
    Standby,
    Waking,
}

impl Heads {
    pub fn probe(
        card: Rc<Card>,
        driver: String,
        nodes: Nodes,
        leasing: Policy,
        timings: Preferences<'_>,
        events: &mut Vec<Event>,
    ) -> io::Result<Option<Self>> {
        let mut heads = Self {
            active: Vec::new(),
            unsupported: Vec::new(),
            recovery: Recovery::default(),
            watch: PollFd::new(card.as_fd().try_clone_to_owned()?)?,
            leases: Leasing::new(leasing, &card),
            nodes,
            allocator: None,
            card,
            driver,
            cookie: 0,
            power: Power::On,
        };
        heads.refresh(Change::Probe, timings, events)?;
        Ok((!heads.active.is_empty()).then_some(heads))
    }

    pub fn disconnected(&self) -> bool {
        self.active.is_empty() && self.recovery.parked.is_empty()
    }

    pub fn reconnect(
        &mut self,
        mut classify: impl FnMut(&std::path::Path, u32, &str) -> Change,
    ) -> Change {
        self.recovery
            .observe(|id, name| classify(&self.card.path, id, name))
    }

    pub fn nodes(&self, id: OutputId) -> io::Result<&Nodes> {
        if !self.active.iter().any(|head| !head.lost && head.id() == id) {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(&self.nodes)
    }

    pub fn sleeping(&self) -> bool {
        self.power != Power::On
    }

    pub fn wake(&mut self) {
        if self.sleeping() {
            self.power = Power::Waking;
        }
    }

    // One card-wide transaction. A rejected test or commit leaves every
    // head active. If readback disagrees, revalidate and repaint immediately.
    pub fn standby(&mut self) -> io::Result<()> {
        let mut request = Request::default();
        for head in &self.active {
            head.standby(&mut request)?;
        }
        request
            .commit(None, |arrays, flags, cookie| {
                arrays.submit(&self.card, flags, cookie)
            })
            .map_err(|(_, error)| error)?;
        // Every signal needs a fresh cover from the moment the card-wide
        // disable commits, even if the first readback fails.
        self.power = Power::Waking;
        for head in &mut self.active {
            head.suspended();
        }
        let mut status = Ok(());
        for head in &mut self.active {
            // All CRTCs have committed. Preserve recovery evidence even
            // when a sibling's readback was already inconsistent.
            if let Err(error) = head.verify_standby(&request) {
                if self.card.lost(&error) || denied(&error) {
                    return Err(error);
                }
                status = Err(error);
            }
        }
        status?;
        self.power = Power::Standby;
        Ok(())
    }

    /// One anonymous hotplug can be attributed to a visible topology
    /// change. Multiple anonymous notifications have no reliable mapping
    /// to the final snapshot, even when a different head disappeared.
    pub fn refresh(
        &mut self,
        change: Change,
        timings: Preferences<'_>,
        events: &mut Vec<Event>,
    ) -> io::Result<()> {
        if self.card.detached()? {
            return Err(Errno::NODEV.into());
        }
        if change == Change::Lease && !self.needs_probe() {
            return self.leases.changed(&self.card, &self.active);
        }
        let resources = self.card.resource_handles()?;
        let mut links = Vec::new();
        let mut ports = Vec::new();
        let mut unsupported = Vec::new();
        let mut failure = None;
        for &handle in resources.connectors() {
            let link = match self.card.port(handle, true, self.leases.policy) {
                Ok(Some(port)) if port.non_desktop => {
                    if self.leases.policy.enabled {
                        ports.push(port);
                    }
                    continue;
                }
                Ok(Some(port)) => self.card.link(&self.driver, port, timings),
                Ok(None) => continue,
                Err(error) => Err(error),
            };
            match link {
                Ok(link) => links.push(link),
                Err(e) if card::gone(&e) => {}
                Err(e) if denied(&e) => return Err(e),
                Err(e) => {
                    unsupported.push(handle);
                    failure.get_or_insert(e);
                }
            }
        }
        // A change to an unsupported connector also explains a card-wide
        // hotplug. Do not tear down its usable peers just because the newly
        // connected screen has no SDR timing.
        let parked = self.recovery.parked.len();
        self.recovery.parked.retain(|parked| {
            links
                .iter()
                .any(|link| link.connector.handle() == parked.id)
                || unsupported.contains(&parked.id)
        });
        let unchanged =
            |head: &Scanout| !head.lost && links.iter().any(|link| head.link.matches(link));
        let same_parked = parked == self.recovery.parked.len();
        let dormant = self
            .recovery
            .parked
            .iter()
            .filter(|link| !unsupported.contains(&link.id))
            .count();
        let port_change = self.leases.observe(&ports);
        let ambiguous = self.recovery.reconcile(change, || {
            !port_change
                && same_parked
                && self.unsupported == unsupported
                && self.active.len() + dormant == links.len()
                && self.active.iter().all(unchanged)
        });
        self.unsupported = unsupported;
        // A failed timing or re-enable can require a fresh black generation.
        // Only inherit rejections on the same monitor and candidates. A real
        // or ambiguous reconnect gets independent signal negotiation.
        let mut rollback = Vec::new();
        let previous = self.active.len();
        self.active.retain(|head| {
            if !ambiguous && unchanged(head) {
                if let Some(retry) = head.rollback() {
                    let handle = head.link.connector.handle();
                    if retry.exhausted {
                        self.recovery.park(handle, head.link.connector.to_string());
                    } else {
                        rollback.push((handle, retry));
                    }
                } else {
                    return true;
                }
            }
            events.push(Event::Removed(head.id()));
            false
        });
        if self.card.revoked() {
            return Err(Errno::ACCESS.into());
        }
        let retained = self.active.len();
        let released = self
            .leases
            .prepare(&self.card, &ports, links.len() > retained)?;
        // Release superseded routes first. Constrained connectors get first
        // choice among the remaining compatible CRTC/primary-plane pairs.
        let mut candidates = Vec::new();
        for link in links {
            if self.active.iter().any(|head| head.link.matches(&link)) {
                continue;
            }
            let id = link.connector.handle();
            if self.recovery.waiting(id) {
                continue;
            }
            let mut routes =
                Route::available(&self.card, &resources, &link.connector, Usage::Desktop);
            if let Ok(routes) = &mut routes {
                self.exclude_active(id, routes);
            }
            candidates.push((link, routes));
        }
        candidates.sort_by_key(|(_, routes)| routes.as_ref().map_or(0, Vec::len));
        for (link, routes) in candidates {
            let id = link.connector.handle();
            let restore = rollback
                .iter()
                .position(|(handle, _)| *handle == id)
                .map(|index| rollback.swap_remove(index).1);
            let restoring = restore
                .as_ref()
                .filter(|r| r.park_on_failure())
                .map(|_| link.connector.to_string());
            let available = routes.and_then(|mut routes| {
                self.exclude_active(id, &mut routes);
                if routes.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "no free XRGB8888 primary route",
                    ));
                }
                Ok(routes)
            });
            match self.recovery.start(
                id,
                restoring,
                || Scanout::start(self.card.clone(), link, &available?, restore),
                |e| self.card.lost(e),
            ) {
                Ok(Some(head)) => {
                    events.push(Event::Added(head.output(&self.nodes)));
                    self.active.push(head);
                }
                Ok(None) => {}
                Err(e) if self.card.lost(&e) || denied(&e) => return Err(e),
                Err(e) => {
                    failure.get_or_insert(e);
                }
            }
        }
        // Only retained heads need powering up. A replacement has already
        // established a black front in its own generation. A no-op property
        // probe alone must not light the displays.
        if self.power == Power::Waking
            || (self.sleeping() && (retained != previous || self.active.len() != retained))
        {
            self.power = Power::On;
            for head in &self.active[..retained] {
                events.push(Event::Waking(head.id()));
            }
        }
        if self.disconnected()
            && let Some(e) = failure
        {
            return Err(e);
        }
        if !self.active.is_empty() {
            if released {
                // The snapshot predates removal of the lessee's scanout.
                self.leases.rescan(&self.card, &self.active);
            } else {
                self.leases
                    .refresh(&self.card, &self.active, &resources, ports);
            }
        }
        Ok(())
    }

    fn exclude_active(&self, connector: connector::Handle, routes: &mut Vec<Route>) {
        routes.retain(|route| {
            !self.leases.reserves(connector, *route)
                && !self
                    .active
                    .iter()
                    .any(|head| head.route().conflicts(*route))
        });
    }

    pub fn present_direct(
        &mut self,
        id: OutputId,
        frame: u64,
        source: impl DirectSource,
        size: [u32; 2],
        stride: u32,
        mode: FlipMode,
    ) -> io::Result<Result<FlipMode, DirectFailure>> {
        let head = self
            .active
            .iter_mut()
            .find(|head| head.id() == id)
            .ok_or(io::ErrorKind::NotFound)?;
        if head.lost || self.power != Power::On {
            return Ok(Err(DirectFailure::Unavailable));
        }
        let mode = mode.for_primary(self.nodes.async_flip, head.direct_mode(), head.vrr());
        match head.present_direct(frame, &mut self.cookie, source, size, stride, mode) {
            Err(e) if self.card.lost(&e) => {
                head.lost = true;
                Ok(Err(DirectFailure::Unavailable))
            }
            other => other,
        }
    }

    pub fn allocate_scanout(
        &mut self,
        id: OutputId,
        encoding: Encoding,
    ) -> io::Result<Option<ScanoutBuffer>> {
        let head = self
            .active
            .iter_mut()
            .find(|head| head.id() == id)
            .ok_or(io::ErrorKind::NotFound)?;
        if head.lost
            || self.power != Power::On
            || self.card.revoked()
            || !head.supports_buffer(encoding)
        {
            return Ok(None);
        }
        if self.allocator.is_none() {
            // Failure to open an unprivileged sibling is not loss of master.
            let render = match self.nodes.open_sibling(&self.card) {
                Ok(Some(fd)) => fd,
                Ok(None) => return Ok(None),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound
                            | io::ErrorKind::Unsupported
                            | io::ErrorKind::PermissionDenied
                    ) || matches!(
                        Errno::from_io_error(&e),
                        Some(Errno::MFILE | Errno::NFILE)
                    ) =>
                {
                    return Ok(None);
                }
                Err(e) => return Err(e),
            };
            self.allocator = Allocator::new(render);
        }
        let Some(allocator) = &self.allocator else {
            return Ok(None);
        };
        match head.allocate_scanout(allocator, encoding) {
            Err(e) if self.card.lost(&e) => {
                head.lost = true;
                Ok(None)
            }
            other => other,
        }
    }

    pub fn present(
        &mut self,
        id: OutputId,
        submit: impl FnOnce(&mut Scanout, &mut u64) -> Result<Admission, PresentError>,
    ) -> Result<Admission, PresentError> {
        let head = self
            .active
            .iter_mut()
            .find(|head| head.id() == id)
            .ok_or_else(|| PresentError::Device(io::ErrorKind::NotFound.into()))?;
        if head.lost || self.power != Power::On || self.card.revoked() {
            return Ok(Admission::Busy);
        }
        match submit(head, &mut self.cookie) {
            Err(PresentError::Device(e)) if self.card.lost(&e) => {
                head.lost = true;
                Ok(Admission::Busy)
            }
            other => other,
        }
    }

    pub fn needs_probe(&self) -> bool {
        self.power == Power::Waking
            || self
                .active
                .iter()
                .any(|head| head.lost || head.rollback().is_some())
    }

    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.needs_probe() {
            return Poll::Ready(Ok(()));
        }
        // A retired CRTC can still have a completion queued on this fd
        // even with no pending frames on the remaining heads.
        self.watch.poll_read_ready(cx)
    }

    pub fn dispatch(&mut self, events: &mut Vec<Event>) -> io::Result<()> {
        // One bounded nonblocking read per turn. Unlike drm-rs receive_events,
        // retain the 64-bit user_data so a recycled CRTC cannot steal a flip.
        receive(&self.watch, |cookie, flip| {
            // A withdrawn output can no longer publish a presentation, but
            // the completion still proves that its old primary was replaced.
            self.card
                .retired
                .completed(&self.card.node, flip.crtc, cookie);
            if let Some(head) = self
                .active
                .iter_mut()
                .find(|head| head.route().crtc == flip.crtc)
                && let Some(event) = head.complete(cookie, flip)?
            {
                events.push(event);
            }
            Ok(())
        })?;
        Ok(())
    }
}

impl Drop for Heads {
    fn drop(&mut self) {
        self.leases.retire(&self.card);
        // Disable first. A refused disable can leave an already readable
        // replacement in the old file's queue, even after loss of master.
        self.active.clear();
        drain_retired(&self.watch, &self.card.node, &self.card.retired);
    }
}

pub(super) fn drain_retired(watch: impl AsFd, node: &Rc<Node>, retired: &Retired) {
    while retired.awaiting(node) {
        let result = receive(&watch, |cookie, flip| {
            retired.completed(node, flip.crtc, cookie);
            Ok(())
        });
        // The original description is nonblocking. Never wait during seat
        // release and never mistake EOF or an error for retirement proof.
        if !matches!(result, Ok(true)) {
            break;
        }
    }
}

fn receive(
    watch: impl AsFd,
    deliver: impl FnMut(u64, PageFlipEvent) -> io::Result<()>,
) -> io::Result<bool> {
    let mut buf = [0; 1024];
    let len = match read(watch, &mut buf) {
        Ok(0) => return Err(Errno::NODEV.into()),
        Ok(len) => len,
        Err(Errno::AGAIN | Errno::INTR) => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    flips(&buf[..len], deliver)?;
    Ok(true)
}

fn flips(
    mut bytes: &[u8],
    mut deliver: impl FnMut(u64, PageFlipEvent) -> io::Result<()>,
) -> io::Result<()> {
    // A DRM read returns whole records, including any driver-specific events.
    while !bytes.is_empty() {
        if bytes.len() < size_of::<drm_event>() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // SAFETY: The checked header is a C struct of two unrestricted u32s.
        let header = unsafe { bytes.as_ptr().cast::<drm_event>().read_unaligned() };
        let len = header.length as usize;
        if len < size_of::<drm_event>() || len > bytes.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let (record, rest) = bytes.split_at(len);
        bytes = rest;
        if header.type_ != DRM_EVENT_FLIP_COMPLETE {
            continue;
        }
        if record.len() < size_of::<drm_event_vblank>() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // SAFETY: The complete UAPI payload above is plain integer data.
        let event = unsafe { record.as_ptr().cast::<drm_event_vblank>().read_unaligned() };
        let crtc = from_u32(event.crtc_id).ok_or(io::ErrorKind::InvalidData)?;
        deliver(
            event.user_data,
            PageFlipEvent {
                crtc,
                frame: event.sequence,
                duration: Duration::from_micros(
                    u64::from(event.tv_sec) * 1_000_000 + u64::from(event.tv_usec),
                ),
            },
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_fixed_modeset_parks_only_that_link_and_waits_for_topology() {
        let mut recovery = Recovery::default();
        let link = from_u32(1).unwrap();
        let peer = from_u32(2).unwrap();
        let fail = || Err::<u32, _>(Errno::NOSPC.into());
        let restoring = || Some("DP-1".to_owned());
        assert!(recovery.start(link, None, fail, card::gone).is_err());
        for fault in [Errno::ACCESS, Errno::NODEV] {
            let error = recovery
                .start(
                    link,
                    restoring(),
                    || Err::<u32, _>(fault.into()),
                    card::gone,
                )
                .unwrap_err();
            assert_eq!(Errno::from_io_error(&error), Some(fault));
            assert!(recovery.parked.is_empty());
        }
        assert_eq!(
            recovery.start(link, restoring(), fail, card::gone).unwrap(),
            None
        );
        assert_eq!(
            recovery.start(peer, None, || Ok(52), card::gone).unwrap(),
            Some(52)
        );
        assert_eq!(
            recovery
                .start::<u32>(
                    link,
                    None,
                    || panic!("property probe retried a failed link"),
                    card::gone
                )
                .unwrap(),
            None
        );
        use std::ffi::OsStr;
        use std::path::Path;

        use udev::EventType;
        let card = Path::new("/sys/devices/gpu/drm/card1");
        let event =
            |recovery: &mut Recovery, path: &Path, connector: Option<&str>, property: bool| {
                recovery.observe(|id, name| {
                    crate::display::classify(
                        card,
                        id,
                        || name.to_owned(),
                        path,
                        EventType::Change,
                        |key| match key {
                            "CONNECTOR" => connector.map(OsStr::new),
                            "HOTPLUG" => Some(OsStr::new("1")),
                            "PROPERTY" if property => Some(OsStr::new("11")),
                            _ => None,
                        },
                    )
                })
            };
        let change = event(&mut recovery, card, None, false);
        assert_eq!(change, Change::Hotplug);
        // A newly attached peer explains this card-wide event. No right
        // to try A again, even if multiple properties arrived with it.
        assert!(!recovery.reconcile(change, || false));
        assert!(recovery.waiting(link));
        event(&mut recovery, card, Some("2"), false);
        event(&mut recovery, &card.join("card1-DP-2"), None, false);
        event(&mut recovery, card, Some("1"), true);
        assert!(recovery.waiting(link));
        event(&mut recovery, card, Some("1"), false);
        event(&mut recovery, card, Some("1"), true);
        assert!(!recovery.waiting(link));
        assert_eq!(recovery.start(link, None, fail, card::gone).unwrap(), None);
        assert!(recovery.waiting(link));
        event(&mut recovery, &card.join("card1-DP-1"), None, false);
        assert_eq!(
            recovery.start(link, None, || Ok(77), card::gone).unwrap(),
            Some(77)
        );
        assert!(recovery.parked.is_empty());
        recovery.park(link, "DP-1".to_owned());
        let change = event(&mut recovery, card, None, false);
        assert!(recovery.reconcile(change, || true));
        assert!(!recovery.waiting(link));
    }

    #[test]
    fn one_read_routes_reversed_completions_with_full_width_cookies() {
        let mut bytes = Vec::new();
        bytes.extend(1_u32.to_ne_bytes());
        bytes.extend(8_u32.to_ne_bytes());
        for (cookie, crtc) in [(1_u64 << 48 | 1, 27_u32), (1, 13)] {
            bytes.extend(DRM_EVENT_FLIP_COMPLETE.to_ne_bytes());
            bytes.extend(32_u32.to_ne_bytes());
            bytes.extend(cookie.to_ne_bytes());
            for field in [23, 123_456, 101, crtc] {
                bytes.extend(field.to_ne_bytes());
            }
        }
        let mut seen = Vec::new();
        flips(&bytes, |cookie, event| {
            assert_eq!(event.frame, 101);
            assert_eq!(event.duration, Duration::from_micros(23_123_456));
            seen.push((cookie, u32::from(event.crtc)));
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, [(1 << 48 | 1, 27), (1, 13)]);
    }
}
