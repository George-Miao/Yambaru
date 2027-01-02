use std::ffi::OsStr;
use std::io;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Instant;

use compio::runtime::fd::PollFd;
use libseat::SeatEvent;
use udev::{EventType, MonitorBuilder, MonitorSocket};

use crate::heads::Heads;
use crate::lease::{LeaseDevice, LeaseDeviceId, LeaseId, LeaseOfferId, Policy, discovery};
use crate::scanout::{DirectFailure, DirectSource, PresentError, Retired, Scanout, denied};
use crate::seat::{Devices, Seat};
use crate::timing::Preferences;
use crate::{
    Admission, Encoding, FlipMode, FlipStamp, FrameRefresh, ScanoutBuffer, SignalPolicy,
    SignalState, TimingFallback, VideoMode, VrrState, card,
};

/// One live modeset. Pair the generation with the session epoch outside the
/// process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OutputId(u64);

impl OutputId {
    pub(super) fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let generation = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .expect("output generation exhausted");
        Self(generation)
    }

    pub fn get(self) -> u64 {
        self.0
    }
}

/// A new SDR scanout. EDID is absent on some virtual connectors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub id: OutputId,
    pub driver: String,
    /// DRM primary major and minor, sampled from this generation's seat fd.
    pub primary: (u32, u32),
    /// The scanout device supports DRM syncobj timelines. Use `open_render`
    /// to check for a usable matching render node before advertising support.
    pub syncobj_timeline: bool,
    pub connector: String,
    pub edid: Option<Vec<u8>>,
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: u32,
    /// An explicit request fell back to the connector's default timing.
    pub timing_fallback: Option<TimingFallback>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The seat permits opening devices. There may not be an output yet.
    Enabled,

    /// Suspend libinput and call [`Display::acknowledge_disable`] this turn.
    Disabled,

    Added(Output),

    /// Same output, freshly probed. Render a new complete frame for the
    /// retained signal target. Only a verified wake or SDR recovery can
    /// authorize input again.
    Waking(OutputId),

    /// Discard any pending frame. A new mode gets a new generation.
    Removed(OutputId),

    /// A matching flip failed signal or refresh verification. Discard this
    /// frame's feedback and consult `signal` and `vrr` before rendering.
    Discarded {
        id: OutputId,
        frame: u64,
        /// The color signal is valid. Only this head needs a fresh receipt
        /// after restoring fixed refresh.
        refresh_only: bool,
    },

    /// The kernel has latched this frame, not merely accepted its submission.
    Flipped {
        id: OutputId,
        frame: u64,
        stamp: FlipStamp,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Change {
    #[default]
    Unrelated,
    Lease,
    Probe,
    Hotplug,
    Ambiguous,
    Retire,
}

impl Change {
    fn merge(self, next: Self) -> Self {
        // Only card-wide HOTPLUG events lack a target. A second such event
        // can hide a disconnect/reconnect on a seemingly unchanged peer.
        match (self, next) {
            (Self::Hotplug, Self::Hotplug) => Self::Ambiguous,
            _ => self.max(next),
        }
    }
}

// The final link snapshot cannot distinguish an uninterrupted connection from
// an unplug + replug with the same EDID. Keep evidence from each queued event.
pub(super) fn classify<'a>(
    card: &Path,
    connector: u32,
    name: impl FnOnce() -> String,
    path: &Path,
    action: EventType,
    property: impl Fn(&str) -> Option<&'a OsStr>,
) -> Change {
    if path == card {
        let target = property("CONNECTOR");
        if let Some(id) = target
            .and_then(OsStr::to_str)
            .and_then(|s| s.parse::<u32>().ok())
            && id != connector
        {
            return Change::Unrelated;
        }
        // A PROPERTY event also carries HOTPLUG=1, but doesn't imply the
        // display went away. Recheck the current mode and EDID in that case.
        if property("PROPERTY").is_none() {
            if target.is_some() {
                return Change::Retire;
            }
            if property("HOTPLUG") == Some(OsStr::new("1")) {
                return Change::Hotplug;
            }
        }
        return Change::Probe;
    }
    if path.parent() == Some(card)
        && let Some((prefix, suffix)) = path
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(|s| s.split_once('-'))
        && card.file_name() == Some(OsStr::new(prefix))
        && name() == suffix
    {
        return match action {
            EventType::Change | EventType::Remove | EventType::Unbind => Change::Retire,
            _ => Change::Probe,
        };
    }
    Change::Unrelated
}

#[derive(Default)]
struct Hotplug {
    pending: Change,
    more: bool,
}

impl Hotplug {
    const BUDGET: usize = 16;

    // Preserve the strongest evidence across turns. Exactly BUDGET events
    // also schedules one more turn: there might not be another fd wake.
    fn drain(&mut self, mut changes: impl Iterator<Item = Change>) -> Option<Change> {
        for _ in 0..Self::BUDGET {
            let Some(change) = changes.next() else {
                self.more = false;
                return Some(std::mem::take(&mut self.pending));
            };
            self.pending = self.pending.merge(change);
        }
        self.more = true;
        None
    }
}

/// The sole dispatcher for libseat, DRM hotplug and one GPU's primary planes.
/// The seat remains usable when no connector is present.
pub struct Display {
    // Drop scanout and its seat device before closing the seat.
    heads: Option<Heads>,
    retired: Rc<Retired>,
    monitor: PollFd<MonitorSocket>,
    hotplug: Hotplug,
    seat: Seat,
    driver: Option<String>,
    leasing: Policy,
    primary: Option<card::Primary>,
    probed_through: u64,
}

impl Display {
    /// Select by exact DRM driver name, or prefer the boot GPU when
    /// unspecified. VKMS defaults to the 1280x720 60 Hz fixture timing.
    pub fn open(driver: Option<&str>) -> io::Result<Self> {
        let seat = Seat::open()?;
        // Start the monitor before the first enumeration, including when the
        // seat is initially inactive, to avoid an enumerate/listen race.
        let monitor = MonitorBuilder::new()?.match_subsystem("drm")?.listen()?;
        Ok(Self {
            heads: None,
            retired: Rc::default(),
            monitor: PollFd::new(monitor)?,
            hotplug: Hotplug::default(),
            seat,
            driver: driver.map(str::to_owned),
            leasing: Policy::default(),
            primary: None,
            probed_through: 0,
        })
    }

    pub fn devices(&self) -> Devices {
        self.seat.devices.clone()
    }

    /// Ask the active seat to switch to a numbered console. Even on success,
    /// keep dispatching normally until the broker reports [`Event::Disabled`].
    pub fn switch_vt(&mut self, vt: u8) -> io::Result<()> {
        if !(1..=12).contains(&vt) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.seat.switch_session(vt.into())
    }

    /// Opt in before the first dispatch. No additional cards are acquired.
    pub fn enable_leasing(&mut self) {
        if self.seat.starting() {
            self.leasing.enabled = true;
        }
    }

    /// Treat one virtual connector on an explicitly selected VKMS guest as
    /// non-desktop. The designation is inert unless leasing is enabled.
    #[cfg(feature = "test-input")]
    pub fn designate_vkms_lease(&mut self, connector: &str) -> io::Result<()> {
        if !self.seat.starting() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.leasing.designate(self.driver.as_deref(), connector)
    }

    /// Inspect the current master and offers without probing DRM.
    pub fn lease_device(&self) -> Option<&LeaseDevice> {
        let heads = self.heads.as_ref()?;
        if !self.seat.active()
            || heads.sleeping()
            || !heads.leases.discoverable
            || heads.card.revoked()
            || heads.active.is_empty()
        {
            return None;
        }
        heads.leases.device.as_ref()
    }

    /// Open an independent, unauthenticated discovery file for a live device.
    pub fn lease_fd(&mut self, device: LeaseDeviceId) -> io::Result<OwnedFd> {
        if self.lease_device().is_none_or(|d| d.id() != device) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let heads = self.heads.as_mut().ok_or(io::ErrorKind::NotConnected)?;
        // A permissions change can leave the seat file usable but prevent
        // a fresh discovery open. Withdraw instead of stranding a new bind.
        discovery(&heads.card).inspect_err(|_| heads.leases.discoverable = false)
    }

    /// Grant exactly the current offers as one kernel lease. The caller
    /// transfers the returned file to the client, never the seat's file.
    /// On success, `finished` fires once on retirement, before route reuse.
    pub fn create_lease(
        &mut self,
        device: LeaseDeviceId,
        connectors: &[LeaseOfferId],
        finished: impl FnOnce() + 'static,
    ) -> io::Result<(LeaseId, OwnedFd)> {
        if self.hotplug.more || self.lease_device().is_none() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let heads = self.heads.as_mut().ok_or(io::ErrorKind::NotConnected)?;
        if heads.needs_probe() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        heads
            .leases
            .create(&heads.card, &heads.active, device, connectors, finished)
    }

    /// Stale generations cannot revoke a later grant. Loss of master can
    /// precede PauseDevice; never issue another ioctl on the revoked file.
    pub fn revoke_lease(&mut self, id: LeaseId) -> io::Result<()> {
        let Some(heads) = &mut self.heads else {
            return Ok(());
        };
        if !self.seat.active() || heads.card.revoked() {
            return Ok(());
        }
        match heads.leases.revoke(&heads.card, &heads.active, Some(id)) {
            Err(error) if denied(&error) && !heads.card.lost(&error) => self.revoke(),
            Err(error) if heads.card.lost(&error) => {
                self.hotplug.pending = Change::Retire;
                self.hotplug.more = true;
                heads.card.revoke();
            }
            result => return result,
        }
        Ok(())
    }

    /// Restrict subsequent probes to this active output's primary node.
    /// Call after binding a hardware renderer. The pin survives VT changes
    /// and zero outputs; revalidate renderer identity on each fresh `Added`.
    pub fn pin_primary(&mut self, id: OutputId) -> io::Result<()> {
        let heads = self.heads.as_ref().ok_or(io::ErrorKind::NotFound)?;
        let nodes = heads.nodes(id)?;
        self.primary.get_or_insert_with(|| nodes.pin(&heads.card));
        Ok(())
    }

    /// Open a new unprivileged render file for explicit synchronization, never
    /// a duplicate DRM master. `None` means no matching timeline-capable node.
    /// Stop submissions on `Removed` and drop the fd after its consumers drain.
    pub fn open_render(&self, id: OutputId) -> io::Result<Option<OwnedFd>> {
        let heads = self.heads.as_ref().ok_or(io::ErrorKind::NotFound)?;
        heads.nodes(id)?.open_render(&heads.card)
    }

    /// After a denied atomic request, suspend input and sharing immediately.
    /// Dispatch by this deadline even if the seat never reports a disable.
    pub fn disable_deadline(&self) -> Option<Instant> {
        self.seat.disable_deadline()
    }

    /// Poll only; release the borrow before dispatching any source.
    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.disable_deadline().is_some() {
            return self.seat.poll_ready(cx);
        }
        if self.hotplug.more {
            return Poll::Ready(Ok(()));
        }
        if let Poll::Ready(result) = self.seat.poll_ready(cx) {
            return Poll::Ready(result);
        }
        if let Poll::Ready(result) = self.monitor.poll_read_ready(cx) {
            return Poll::Ready(result);
        }
        match &self.heads {
            Some(heads) => heads.poll_ready(cx),
            None => Poll::Pending,
        }
    }

    /// Dispatch initially and on readiness. Seat loss and hotplug invalidate
    /// old presentation work before processing any queued DRM completion.
    /// Ask for the connector's startup policy only when probing modes.
    pub fn dispatch(
        &mut self,
        timings: impl Fn(&str) -> Option<VideoMode>,
    ) -> io::Result<Vec<Event>> {
        let mut events = Vec::new();
        match self.seat.dispatch()? {
            Some(SeatEvent::Disable) => {
                self.remove(&mut events);
                events.push(Event::Disabled);
                return Ok(events);
            }
            Some(SeatEvent::Enable) => {
                events.push(Event::Enabled);
                self.hotplug.pending = Change::Probe;
            }
            None if self.disable_deadline().is_some() => return Ok(events),
            None => {}
        }
        let changes = self.monitor.iter().map(|event| {
            // A lessee closing its last file is not a connector hotplug.
            // In particular, do not force-probe or reset any desktop head.
            if event.property_value("LEASE") == Some(OsStr::new("1")) {
                return match &self.heads {
                    Some(heads)
                        if event.syspath() == heads.card.path && heads.leases.device.is_some() =>
                    {
                        Change::Lease
                    }
                    _ => Change::Unrelated,
                };
            }
            let Some(heads) = &mut self.heads else {
                return Change::Probe;
            };
            let card = &heads.card.path;
            let path = event.syspath();
            if event.sequence_number() <= self.probed_through {
                return Change::Unrelated;
            }
            if path == card && matches!(event.event_type(), EventType::Remove | EventType::Unbind) {
                return Change::Retire;
            }
            // Even notifications for a connector not yet driving a plane
            // must trigger discovery. Mark explicit retirements per head.
            if path != card && path.parent() != Some(card) {
                return Change::Unrelated;
            }
            let mut change = if event.property_value("PROPERTY").is_none() {
                if path != card
                    || event.property_value("CONNECTOR").is_some()
                    || event.property_value("HOTPLUG") == Some(OsStr::new("1"))
                {
                    heads.leases.invalidated = true;
                }
                heads.reconnect(|card, id, name| {
                    classify(
                        card,
                        id,
                        || name.to_owned(),
                        path,
                        event.event_type(),
                        |key| event.property_value(key),
                    )
                })
            } else {
                Change::Probe
            };
            let card = &heads.card.path;
            for head in &mut heads.active {
                match classify(
                    card,
                    head.link.connector.handle().into(),
                    || head.link.connector.to_string(),
                    path,
                    event.event_type(),
                    |key| event.property_value(key),
                ) {
                    Change::Retire => head.lost = true,
                    Change::Hotplug => change = Change::Hotplug,
                    _ => {}
                }
            }
            change
        });
        let Some(change) = self.hotplug.drain(changes) else {
            // Yield to input, IPC and seat processing without delivering a
            // flip or allowing a draw against a possibly retired generation.
            return Ok(events);
        };
        if !self.seat.active() {
            return Ok(events);
        }
        let changed =
            change != Change::Unrelated || self.heads.as_ref().is_some_and(Heads::needs_probe);
        if changed {
            let before = events.len();
            let through = std::fs::read_to_string("/sys/kernel/uevent_seqnum")?
                .trim()
                .parse()
                .map_err(|_| io::ErrorKind::InvalidData)?;
            if change == Change::Retire {
                self.remove(&mut events);
            }
            if let Some(heads) = &mut self.heads {
                match heads.refresh(change, &timings, &mut events) {
                    Ok(()) if heads.disconnected() => self.heads = None,
                    Ok(()) => {}
                    Err(e) if heads.card.lost(&e) => self.remove(&mut events),
                    Err(e) if denied(&e) => {
                        self.revoke();
                        self.remove(&mut events);
                        return Ok(events);
                    }
                    Err(e) => return Err(e),
                }
            }
            // An already-connected alternative will not send a new uevent.
            // Release the old card first, then try the filtered candidates
            // once. An empty result sleeps until the next seat or DRM change.
            if self.heads.is_none() {
                self.connect(&timings, &mut events)?;
            }
            // Suppress trailing notifications for an already reconciled
            // transition. A no-op probe must not hide a queued unplug.
            if events.len() != before {
                self.probed_through = through;
            }
        }
        if let Some(heads) = &mut self.heads
            && let Err(e) = heads.dispatch(&mut events)
        {
            if !heads.card.lost(&e) {
                if denied(&e) {
                    self.revoke();
                    self.remove(&mut events);
                    return Ok(events);
                }
                return Err(e);
            }
            self.remove(&mut events);
            self.connect(&timings, &mut events)?;
        }
        Ok(events)
    }

    fn connect(&mut self, timings: Preferences<'_>, events: &mut Vec<Event>) -> io::Result<()> {
        self.heads = card::connect(
            &self.seat.devices,
            self.driver.as_deref(),
            self.primary.as_ref(),
            &self.retired,
            self.leasing,
            timings,
            events,
        )?;
        Ok(())
    }

    fn revoke(&mut self) {
        if let Some(heads) = &mut self.heads {
            heads.card.revoke();
        }
        self.seat.revoke();
    }

    fn remove(&mut self, events: &mut Vec<Event>) {
        if let Some(heads) = self.heads.take() {
            // A read error may retire a card just probed in this batch.
            // Never publish a transient generation or a stale completion.
            for head in &heads.active {
                let id = head.id();
                let mut published = true;
                events.retain(|event| match event {
                    Event::Added(output) if output.id == id => {
                        published = false;
                        false
                    }
                    Event::Waking(output)
                    | Event::Flipped { id: output, .. }
                    | Event::Discarded { id: output, .. } => *output != id,
                    _ => true,
                });
                if published {
                    events.push(Event::Removed(id));
                }
            }
        }
    }

    /// Stop scanout together without disconnecting the modes. Each head
    /// must have a settled signal (PQ, SDR or verified SDR fallback), an
    /// opaque cover presented by the caller and no pending flip.
    pub fn standby(&mut self) -> io::Result<()> {
        let heads = self.heads.as_mut().ok_or(io::ErrorKind::NotConnected)?;
        if !self.seat.active() || self.hotplug.more || heads.sleeping() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let result = heads
            .leases
            .revoke(&heads.card, &heads.active, None)
            .and_then(|()| heads.standby());
        if let Err(error) = &result
            && denied(error)
            && !heads.card.lost(error)
        {
            self.revoke();
        }
        result
    }

    /// Rendering stays paused until dispatch has reconciled the connector
    /// list and returned `Waking` for each surviving output.
    pub fn sleeping(&self) -> bool {
        self.heads.as_ref().is_some_and(Heads::sleeping)
    }

    pub fn wake(&mut self) {
        if let Some(heads) = &mut self.heads {
            heads.wake();
        }
    }

    /// Acknowledge once per `Disabled`, after libinput has suspended.
    pub fn acknowledge_disable(&mut self) -> io::Result<()> {
        self.seat.acknowledge_disable()
    }

    fn head_mut(&mut self, id: OutputId) -> io::Result<&mut Scanout> {
        self.heads
            .as_mut()
            .and_then(|heads| {
                heads
                    .active
                    .iter_mut()
                    .find(|head| !head.lost && head.id() == id)
            })
            .ok_or(io::ErrorKind::NotFound.into())
    }

    /// Negotiate once per `Added`, before the first frame. The first target
    /// is always SDR; recheck `signal` after the first confirmed flip.
    pub fn configure_signal(
        &mut self,
        id: OutputId,
        policy: SignalPolicy,
        white_nits: u16,
        renderer_pq: bool,
    ) -> io::Result<SignalState> {
        self.head_mut(id)?
            .configure_signal(policy, white_nits, renderer_pq)
    }

    /// Request a changed policy or reference white on an existing output.
    /// `None` leaves the generation untouched; retry after pending work or
    /// recovery completes. Only an unknown generation returns `NotFound`.
    /// On acceptance, compose a fresh frame even if the encoding is unchanged.
    pub fn request_signal(
        &mut self,
        id: OutputId,
        policy: SignalPolicy,
        white_nits: u16,
        renderer_pq: bool,
    ) -> io::Result<Option<SignalState>> {
        let heads = self.heads.as_mut().ok_or(io::ErrorKind::NotFound)?;
        let awake = self.seat.active() && !self.hotplug.more && !heads.sleeping();
        let head = heads
            .active
            .iter_mut()
            .find(|head| head.id() == id)
            .ok_or(io::ErrorKind::NotFound)?;
        if !awake || head.lost {
            return Ok(None);
        }
        Ok(head.request_signal(policy, white_nits, renderer_pq))
    }

    /// Read cached state for this generation without probing devices.
    /// Use [`SignalState::settled`] to distinguish an active signal from
    /// the previous image while a change or recovery is pending.
    pub fn signal(&self, id: OutputId) -> io::Result<SignalState> {
        self.heads
            .as_ref()
            .and_then(|heads| heads.active.iter().find(|head| head.id() == id))
            .map(Scanout::signal)
            .ok_or(io::ErrorKind::NotFound.into())
    }

    /// Read this generation's cached refresh state without probing DRM.
    pub fn vrr(&self, id: OutputId) -> io::Result<VrrState> {
        self.heads
            .as_ref()
            .and_then(|heads| heads.active.iter().find(|head| head.id() == id))
            .map(Scanout::vrr)
            .ok_or(io::ErrorKind::NotFound.into())
    }

    /// Set eligibility without changing an in-flight request. Schedule a
    /// frame if this returns true; reconcile again after each completion.
    /// Only unknown generations return `NotFound`.
    pub fn request_vrr(&mut self, id: OutputId, enable: bool) -> io::Result<bool> {
        let heads = self.heads.as_mut().ok_or(io::ErrorKind::NotFound)?;
        let awake = self.seat.active() && !heads.sleeping();
        let head = heads
            .active
            .iter_mut()
            .find(|head| head.id() == id)
            .ok_or(io::ErrorKind::NotFound)?;
        let needed = head.request_vrr(enable);
        Ok(awake && !head.lost && needed)
    }

    /// The renderer rejected its PQ target. No frame may be pending.
    pub fn reject_hdr(&mut self, id: OutputId) -> io::Result<SignalState> {
        self.head_mut(id)?.reject_hdr()
    }

    /// The last latched direct flip mode, or `None` for a composed primary.
    /// Submission alone does not change this, nor does discarding feedback.
    pub fn direct_mode(&self, id: OutputId) -> io::Result<Option<FlipMode>> {
        self.heads
            .as_ref()
            .and_then(|heads| heads.active.iter().find(|head| head.id() == id))
            .map(Scanout::direct_mode)
            .ok_or(io::ErrorKind::NotFound.into())
    }

    /// Try an acquired, validated LINEAR XRGB8888 DMA-BUF at offset zero.
    /// The caller must guarantee full-output equivalence to composition.
    /// Ownership of the read follows actual scanout, not frame feedback.
    /// `Async` permits tearing, but can fall back to `Sync`. The returned
    /// mode is the accepted submission, not proof of presentation.
    ///
    /// An inner error declines the attempt without consuming the frame;
    /// retry with `present` on the same generation. As for `present`, an
    /// unavailable seat or busy head cannot accept either path.
    pub fn present_direct(
        &mut self,
        id: OutputId,
        frame: u64,
        source: impl DirectSource,
        size: [u32; 2],
        stride: u32,
        mode: FlipMode,
    ) -> io::Result<Result<FlipMode, DirectFailure>> {
        let heads = self.heads.as_mut().ok_or(io::ErrorKind::NotFound)?;
        if !self.seat.active() || self.hotplug.more {
            return Ok(Err(DirectFailure::Unavailable));
        }
        match heads.present_direct(id, frame, source, size, stride, mode) {
            Err(error) if denied(&error) => {
                self.revoke();
                Ok(Err(DirectFailure::Unavailable))
            }
            other => other,
        }
    }

    /// No path can presently submit. A refusal during seat or topology
    /// reconciliation is not evidence against an output's buffer format.
    pub fn submissions_blocked(&self) -> bool {
        !self.seat.active() || self.hotplug.more
    }

    /// Allocate one explicit LINEAR DMA-BUF on this generation's GPU. `None`
    /// leaves the ordinary [`Self::present`] path available when the driver,
    /// plane or current session cannot support fenced composition.
    pub fn allocate_scanout(
        &mut self,
        id: OutputId,
        encoding: Encoding,
    ) -> io::Result<Option<ScanoutBuffer>> {
        if self.submissions_blocked() {
            return Ok(None);
        }
        let heads = self.heads.as_mut().ok_or(io::ErrorKind::NotFound)?;
        match heads.allocate_scanout(id, encoding) {
            Err(error) if denied(&error) => {
                self.revoke();
                Ok(None)
            }
            other => other,
        }
    }

    /// Queue a complete composed image with its producer's sync_file. The
    /// kernel takes its own fence reference on success. Keep GPU use separate
    /// from [`ScanoutBuffer::available`], even when a submission is declined.
    /// Pass `None` only for an already-signaled producer.
    ///
    /// Retry [`Admission::Busy`] with the same producer. On
    /// [`Admission::Rejected`], use [`Self::present`] in the same encoding,
    /// invalidating both dumb slots' damage history.
    pub fn present_buffer(
        &mut self,
        id: OutputId,
        frame: u64,
        buffer: &ScanoutBuffer,
        fence: Option<BorrowedFd<'_>>,
        refresh: FrameRefresh,
    ) -> io::Result<Admission> {
        self.compose(id, |head, cookie| {
            head.present_buffer(frame, cookie, buffer, fence, refresh)
        })
    }

    /// Render the idle buffer (pixels, width, height, byte stride) for the
    /// current encoding. The staged frame may veto an earlier VRR request.
    /// A busy or retiring output returns false without invoking `draw`.
    /// Recheck the signal on decline: a rejected transition may now require
    /// a new SDR image, or a replacement generation after a failed wake.
    pub fn present(
        &mut self,
        id: OutputId,
        frame: u64,
        encoding: Encoding,
        draw: impl FnOnce(&mut [u8], i32, i32, usize) -> io::Result<FrameRefresh>,
    ) -> io::Result<bool> {
        let admission = self.compose(id, |head, cookie| {
            Ok(if head.present(id, frame, encoding, cookie, draw)? {
                Admission::Accepted
            } else {
                Admission::Rejected
            })
        })?;
        Ok(admission == Admission::Accepted)
    }

    fn compose(
        &mut self,
        id: OutputId,
        submit: impl FnOnce(&mut Scanout, &mut u64) -> Result<Admission, PresentError>,
    ) -> io::Result<Admission> {
        if self.submissions_blocked() {
            return Ok(Admission::Busy);
        }
        let heads = self.heads.as_mut().ok_or(io::ErrorKind::NotFound)?;
        match heads.present(id, submit) {
            Ok(admission) => Ok(admission),
            Err(PresentError::Retired) => Ok(Admission::Rejected),
            Err(PresentError::Denied) => {
                self.revoke();
                Ok(Admission::Busy)
            }
            Err(PresentError::Device(e) | PresentError::Draw(e) | PresentError::Rejected(_, e)) => {
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_budget_finishes_without_another_descriptor_event() {
        let mut hotplug = Hotplug::default();
        let mut batch = std::iter::repeat_n(Change::Probe, Hotplug::BUDGET);
        assert_eq!(hotplug.drain(&mut batch), None);
        assert!(hotplug.more);
        assert_eq!(hotplug.drain(&mut batch), Some(Change::Probe));
        assert!(!hotplug.more);
        assert_eq!(hotplug.drain(&mut batch), Some(Change::Unrelated));
    }

    #[test]
    fn hotplug_behind_unrelated_traffic_retires_before_flips_resume() {
        let mut hotplug = Hotplug::default();
        let mut burst = std::iter::repeat_n(Change::Unrelated, Hotplug::BUDGET + 4)
            .chain([Change::Retire])
            .chain(std::iter::repeat_n(Change::Probe, Hotplug::BUDGET));
        assert_eq!(hotplug.drain(&mut burst), None);
        assert_eq!(hotplug.drain(&mut burst), None);
        assert_eq!(hotplug.drain(&mut burst), Some(Change::Retire));
        assert!(!hotplug.more);
    }

    #[test]
    fn unscoped_replug_survives_budget_boundary_and_peer_disconnect() {
        let mut hotplug = Hotplug::default();
        let mut burst = std::iter::repeat_n(Change::Unrelated, Hotplug::BUDGET - 1).chain([
            Change::Hotplug,
            Change::Hotplug,
            Change::Hotplug,
        ]);
        assert_eq!(hotplug.drain(&mut burst), None);
        assert_eq!(hotplug.drain(&mut burst), Some(Change::Ambiguous));

        let mut noisy = std::iter::once(Change::Hotplug)
            .chain(std::iter::repeat_n(Change::Unrelated, Hotplug::BUDGET - 1));
        assert_eq!(hotplug.drain(&mut noisy), None);
        assert_eq!(hotplug.drain(&mut noisy), Some(Change::Hotplug));
    }

    #[test]
    fn queued_hotplug_survives_matching_final_edid_but_ignores_other_connectors() {
        let card = Path::new("/sys/devices/gpu/drm/card1");
        let change = |path: &Path, properties: &[(&str, &str)]| {
            classify(
                card,
                42,
                || "HDMI-A-1".to_owned(),
                path,
                EventType::Change,
                |key| {
                    properties
                        .iter()
                        .find(|(k, _)| *k == key)
                        .map(|(_, v)| OsStr::new(v))
                },
            )
        };
        assert_eq!(change(card, &[("HOTPLUG", "1")]), Change::Hotplug);
        assert_eq!(change(card, &[("CONNECTOR", "42")]), Change::Retire);
        assert_eq!(change(&card.join("card1-HDMI-A-1"), &[]), Change::Retire);
        assert_eq!(change(&card.join("card1-HDMI-A-2"), &[]), Change::Unrelated);
        assert_eq!(
            change(card, &[("HOTPLUG", "1"), ("CONNECTOR", "43")]),
            Change::Unrelated
        );
        assert_eq!(
            change(card, &[("HOTPLUG", "1"), ("PROPERTY", "7")]),
            Change::Probe
        );
    }
}
