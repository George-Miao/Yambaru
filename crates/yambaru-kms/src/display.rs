use std::io;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use compio::runtime::fd::PollFd;
use libseat::SeatEvent;
use udev::{EventType, MonitorBuilder, MonitorSocket};

use crate::scanout::{PresentError, Scanout};
use crate::seat::{Devices, Seat};
use crate::{FlipStamp, card};

/// One live modeset. Pair the generation with the session epoch outside the process.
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

/// An active XRGB8888 scanout. EDID is absent on some virtual connectors.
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The seat permits opening devices. There may not be an output yet.
    Enabled,

    /// Suspend libinput and call [`Display::acknowledge_disable`] this turn.
    Disabled,

    Added(Output),

    /// Discard any pending frame. A new mode gets a new generation.
    Removed(OutputId),

    /// The kernel has latched this frame, not merely accepted its submission.
    Flipped {
        id: OutputId,
        frame: u64,
        stamp: FlipStamp,
    },
}

/// The sole dispatcher for libseat, DRM hotplug and the active primary plane.
/// The seat remains usable when no connector is present.
pub struct Display {
    // Drop scanout and its seat device before closing the seat.
    scanout: Option<Scanout>,
    monitor: PollFd<MonitorSocket>,
    seat: Seat,
    driver: Option<String>,
    lost: bool,
}

impl Display {
    /// Select by exact DRM driver name, or prefer the boot GPU when unspecified.
    /// VKMS uses the fixed 1280x720 60 Hz fixture timing.
    pub fn open(driver: Option<&str>) -> io::Result<Self> {
        let seat = Seat::open()?;
        // Start the monitor before the first enumeration, including when the
        // seat is initially inactive, to avoid an enumerate/listen race.
        let monitor = MonitorBuilder::new()?.match_subsystem("drm")?.listen()?;
        Ok(Self {
            scanout: None,
            monitor: PollFd::new(monitor)?,
            seat,
            driver: driver.map(str::to_owned),
            lost: false,
        })
    }

    pub fn devices(&self) -> Devices {
        self.seat.devices.clone()
    }

    /// Open a new unprivileged render file for explicit synchronization, never
    /// a duplicate DRM master. `None` means no matching timeline-capable node.
    /// Stop submissions on `Removed` and drop the fd after its consumers drain.
    pub fn open_render(&self, id: OutputId) -> io::Result<Option<OwnedFd>> {
        let scanout = self
            .scanout
            .as_ref()
            .filter(|scanout| !self.lost && scanout.id() == id)
            .ok_or(io::ErrorKind::NotFound)?;
        scanout.open_render()
    }

    /// Poll only; release the borrow before dispatching any source.
    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.lost {
            return Poll::Ready(Ok(()));
        }
        if let Poll::Ready(result) = self.seat.poll_ready(cx) {
            return Poll::Ready(result);
        }
        if let Poll::Ready(result) = self.monitor.poll_read_ready(cx) {
            return Poll::Ready(result);
        }
        match &self.scanout {
            Some(scanout) => scanout.poll_ready(cx),
            None => Poll::Pending,
        }
    }

    /// Dispatch initially and on readiness. Seat loss and hotplug invalidate
    /// old presentation work before processing any queued DRM completion.
    pub fn dispatch(&mut self) -> io::Result<Vec<Event>> {
        let mut events = Vec::new();
        let mut changed = false;
        match self.seat.dispatch()? {
            Some(SeatEvent::Disable) => {
                self.remove(&mut events);
                events.push(Event::Disabled);
                return Ok(events);
            }
            Some(SeatEvent::Enable) => {
                events.push(Event::Enabled);
                changed = true;
            }
            None => {}
        }
        for event in self.monitor.iter().take(16) {
            if let Some(scanout) = &self.scanout {
                if !event.syspath().starts_with(&scanout.card.path) {
                    continue;
                }
                self.lost |=
                    event.event_type() == EventType::Remove && event.syspath() == scanout.card.path;
            }
            changed = true;
        }
        if !self.seat.active() {
            return Ok(events);
        }
        if let Some(scanout) = &mut self.scanout {
            if changed && !self.lost {
                self.lost = match scanout.link.current(&scanout.card) {
                    Ok(current) => !current,
                    Err(e) if card::gone(&e) => true,
                    Err(e) => return Err(e),
                };
            }
            if !self.lost
                && let Err(e) = scanout.dispatch(&mut events)
            {
                if !card::gone(&e) {
                    return Err(e);
                }
                self.lost = true;
            }
        }
        if self.lost {
            self.remove(&mut events);
            changed = true;
        }
        if changed && self.scanout.is_none() {
            self.scanout = card::connect(&self.seat.devices, self.driver.as_deref())?;
            if let Some(scanout) = &self.scanout {
                events.push(Event::Added(scanout.output()));
            }
        }
        Ok(events)
    }

    fn remove(&mut self, events: &mut Vec<Event>) {
        self.lost = false;
        if let Some(scanout) = self.scanout.take() {
            events.push(Event::Removed(scanout.id()));
        }
    }

    /// Acknowledge once per `Disabled`, after libinput has suspended.
    pub fn acknowledge_disable(&mut self) -> io::Result<()> {
        self.seat.acknowledge_disable()
    }

    /// Render a complete frame into the idle buffer (pixels, width, height,
    /// byte stride). Return `false` if busy or retiring; keep damage until the
    /// next wake. A stale generation returns `NotFound` without invoking draw.
    pub fn present(
        &mut self,
        id: OutputId,
        frame: u64,
        draw: impl FnOnce(&mut [u8], i32, i32, usize) -> io::Result<()>,
    ) -> io::Result<bool> {
        let scanout = self.scanout.as_mut().ok_or(io::ErrorKind::NotFound)?;
        if self.lost {
            return Ok(false);
        }
        match scanout.present(id, frame, draw) {
            Ok(submitted) => Ok(submitted),
            Err(PresentError::Device(e)) if card::gone(&e) => {
                self.lost = true;
                Ok(false)
            }
            Err(PresentError::Device(e) | PresentError::Draw(e)) => Err(e),
        }
    }
}
