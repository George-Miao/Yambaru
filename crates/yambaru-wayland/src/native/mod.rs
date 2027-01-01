//! Single-owner libinput source for the Compio session thread.

mod devices;
mod events;
mod pad;
mod pointer;
mod seat;
mod switches;
mod tablet;
#[cfg(test)]
mod tests;
mod touch;

use std::cell::RefCell;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::rc::Rc;
use std::task::{Context, Poll};

use compio::runtime::fd::PollFd;
use devices::{Binding, Change, Nodes, Restricted, Source};
pub use devices::{Release, Sources};
#[cfg(test)]
pub(crate) use devices::{replay_keys, with_release};
pub use events::keyboard_resets_supported;
use input::event::{DeviceEvent, EventTrait};
use input::{Device, DeviceCapability, Event as InputEvent, Libinput};
pub use pad::{Acceleration, Config, Pad, Profile, ResolutionSource};
use pointer::Pointer;
pub use pointer::{Mouse, MouseProfile, Setting};
use rustix::time::{ClockId, clock_gettime};
use seat::Seat;
pub use seat::{Event, Gesture, GestureInfo, GestureState, Owner, Phase, Stats};
pub(crate) use seat::{FingerScroll, VtKey};
pub use switches::Switches;
use tablet::Digitizer;
pub use tablet::{Tablet, TabletInfo, TabletTarget, Tip, Tool};
pub use touch::Touch;
use touch::Touchscreen;

use crate::TrackpadError;

const BATCH: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Queue {
    Pending,
    Drained,
}

impl Queue {
    fn drain(mut next: impl FnMut() -> Option<()>) -> Self {
        for _ in 0..BATCH {
            if next().is_none() {
                return Self::Drained;
            }
        }
        // An extra turn for an exact batch is cheaper than peeking beyond
        // the cap. The fd need not be readable on that turn.
        Self::Pending
    }
}

struct Connection {
    binding: Binding,
    device: Device,
    pointer: Pointer,
    keyboard_vt_keys: Option<u16>,
    switches: Switches,
    touchscreen: Option<Touchscreen>,
    tablet: Option<Digitizer>,
}

// None is not a keyboard. A media-key device still counts as a source
// even when it cannot produce any console chord.
fn probe_keyboard(device: &Device) -> Option<u16> {
    device
        .has_capability(DeviceCapability::Keyboard)
        .then(|| VtKey::mask(|code| device.keyboard_has_key(code) == Ok(true)))
}

fn retire_source(
    seat: &mut Seat,
    device: u64,
    nodes: &Nodes,
    emit: &mut impl FnMut(Event, Sources<'_>),
) {
    seat.cancel(device, now_us(), &mut |event| {
        emit(event, Sources::new(nodes))
    });
    emit(Event::DeviceLost { device }, Sources::new(nodes));
}

// An unowned swipe interrupts an input grant just like a routed event.
// Keep its exact queue position without exposing it on the public seat.
pub(crate) enum Delivery<'a> {
    Routed(Event, Sources<'a>),
    ConsumedGesture,
}

/// Owns the context and the only registration for its readiness descriptor.
/// Use `poll_ready` even after a dispatch: queued work need not wake the fd.
pub struct Input {
    ready: Option<PollFd<OwnedFd>>,
    context: Libinput,
    nodes: Rc<RefCell<Nodes>>,
    devices: Vec<Connection>,
    seat: Seat,
    queue: Queue,
    stale: bool,
}

impl Input {
    /// Pass the active physical seat name and its restricted open/close
    /// operations. No device is opened independently of that seat.
    pub fn new(
        seat: &str,
        open: impl Fn(&Path, i32) -> io::Result<OwnedFd> + 'static,
        close: impl Fn(OwnedFd) -> io::Result<()> + 'static,
        config: Config,
    ) -> io::Result<Self> {
        config.validate().map_err(io::Error::other)?;
        let nodes = Rc::default();
        let mut context = Libinput::new_with_udev(Restricted {
            nodes: Rc::clone(&nodes),
            open,
            close,
        });
        context
            .udev_assign_seat(seat)
            .map_err(|()| io::Error::other("libinput seat assignment failed"))?;
        let ready = PollFd::new(context.as_fd().try_clone_to_owned()?)?;
        Ok(Self {
            ready: Some(ready),
            context,
            nodes,
            devices: Vec::new(),
            seat: Seat::new(config),
            queue: Queue::Pending,
            stale: false,
        })
    }

    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &self.ready {
            None => Poll::Pending,
            Some(_) if self.queue == Queue::Pending => Poll::Ready(Ok(())),
            Some(fd) => fd.poll_read_ready(cx),
        }
    }

    /// Drain at most one batch. Configure additions already in the queue
    /// before letting libinput read the first motion from those devices.
    pub fn dispatch(&mut self, mut emit: impl FnMut(Event, Sources<'_>)) -> io::Result<()> {
        self.dispatch_while(|delivery| {
            if let Delivery::Routed(event, sources) = delivery {
                emit(event, sources);
            }
            true
        })
    }

    // A seat transition ends delivery before translating the next event.
    // Its owner will cancel the context, including unread kernel frames.
    pub(crate) fn dispatch_while(
        &mut self,
        mut emit: impl FnMut(Delivery<'_>) -> bool,
    ) -> io::Result<()> {
        if self.ready.is_none() {
            return Ok(());
        }
        if self.queue == Queue::Drained {
            self.context.dispatch()?;
        }
        let mut keep = true;
        self.queue = Queue::drain(|| {
            let event = self.context.next()?;
            if !self.stale {
                self.process(event, &mut |event, sources| {
                    keep &= emit(Delivery::Routed(event, sources))
                });
                if self.seat.take_consumed_gesture() {
                    keep &= emit(Delivery::ConsumedGesture);
                }
            }
            keep.then_some(())
        });
        if !keep {
            self.queue = Queue::Pending;
        }
        if self.queue == Queue::Pending {
            return Ok(());
        }
        if self.stale {
            self.seat.settle();
            self.context
                .resume()
                .map_err(|()| io::Error::other("libinput resume failed"))?;
            self.stale = false;
            self.queue = Queue::Pending;
        } else {
            self.reconcile(&mut |event, sources| {
                emit(Delivery::Routed(event, sources));
            });
            // Libinput inverts wheel values at enqueue time. Readback must
            // still describe those values when the last frame is translated.
            // Reopening a pointer can itself have queued more work.
            if self.queue == Queue::Drained && self.seat.settle() {
                self.configure();
            }
        }
        Ok(())
    }

    fn reconcile(&mut self, emit: &mut impl FnMut(Event, Sources<'_>)) {
        // A restricted close can mean temporary suspension. Only reconcile
        // once every event in this dispatch has reached its queue position.
        let mut nodes = self.nodes.borrow_mut();
        if !nodes.changed {
            return;
        }
        for connection in &mut self.devices {
            let Some(change) = connection
                .binding
                .reconcile(&mut nodes, connection.device.sysname())
            else {
                continue;
            };
            retire_source(&mut self.seat, connection.binding.id, &nodes, emit);
            if let Change::Resumed(hardware) = change {
                connection.keyboard_vt_keys = probe_keyboard(&connection.device);
                connection
                    .pointer
                    .resume(&mut connection.device, hardware, &self.seat);
                self.queue = Queue::Pending;
            }
        }
        nodes.finish();
    }

    fn process(&mut self, event: InputEvent, emit: &mut impl FnMut(Event, Sources<'_>)) {
        let mut device = event.device();
        if matches!(event, InputEvent::Device(DeviceEvent::Added(_))) {
            let bound = self.nodes.borrow_mut().bind(device.sysname());
            if let Some((binding, hardware)) = bound {
                self.devices.push(Connection {
                    pointer: Pointer::add(&mut device, binding.id, hardware, &self.seat),
                    keyboard_vt_keys: probe_keyboard(&device),
                    switches: Switches::probe(&device),
                    touchscreen: Touchscreen::probe(&device),
                    tablet: Digitizer::probe(&device),
                    binding,
                    device,
                });
            }
            return;
        }
        let Some(index) = self.devices.iter().position(|live| live.device == device) else {
            return;
        };
        if matches!(event, InputEvent::Device(DeviceEvent::Removed(_))) {
            let binding = self.devices.swap_remove(index).binding;
            binding.retire(&mut self.nodes.borrow_mut());
            retire_source(&mut self.seat, binding.id, &self.nodes.borrow(), emit);
        } else if let Some(event) =
            self.devices[index].translate(&mut self.seat, event, &self.nodes)
        {
            let nodes = self.nodes.borrow();
            let connection = &self.devices[index];
            let mut sources = connection.binding.sources(&nodes, &self.seat, &event);
            match event {
                Event::Touch { .. } => {
                    if let Some(screen) = &connection.touchscreen {
                        sources.source = Source::Touch(screen.output(&self.seat.applied));
                    }
                }
                Event::Tablet { .. } => {
                    if let Some(tablet) = &connection.tablet {
                        sources.source = Source::Tablet(tablet.info(&self.seat.applied));
                    }
                }
                _ => {}
            }
            emit(event, sources);
        }
    }

    pub fn pads(&self) -> impl Iterator<Item = &Pad> {
        self.devices
            .iter()
            .filter_map(|device| match &device.pointer {
                Pointer::Pad(pad) => Some(&pad.status),
                _ => None,
            })
    }

    pub fn mice(&self) -> impl Iterator<Item = &Mouse> {
        self.devices
            .iter()
            .filter_map(|device| match &device.pointer {
                Pointer::Mouse(mouse) => Some(mouse),
                _ => None,
            })
    }

    pub fn switches(&self) -> Switches {
        // A restricted reopen retains the libinput device and its logical
        // switches. Seat suspension and removal discard the connection.
        Switches::aggregate(
            self.devices
                .iter()
                .filter(|d| d.binding.active())
                .map(|d| d.switches),
        )
    }

    pub(crate) fn has_pointer(&self) -> bool {
        let nodes = self.nodes.borrow();
        self.devices.iter().any(|device| {
            device.binding.active()
                && !device.binding.closing(&nodes)
                && device.device.has_capability(DeviceCapability::Pointer)
        })
    }

    pub fn has_touchscreen(&self) -> bool {
        let nodes = self.nodes.borrow();
        self.devices.iter().any(|device| {
            device.touchscreen.is_some()
                && device.binding.active()
                && !device.binding.closing(&nodes)
        })
    }

    /// True only after draining and reconciling the complete libinput queue.
    pub fn drained(&self) -> bool {
        self.queue == Queue::Drained
    }

    /// Revalidate a pending command against the original restricted opens.
    pub fn live(&self, release: Release) -> bool {
        self.ready.is_some() && !self.stale && self.nodes.borrow().live(release)
    }

    fn admitted_keyboards(&self) -> impl Iterator<Item = (u64, u16)> {
        self.devices
            .iter()
            .filter(|connection| connection.binding.active())
            .filter_map(|connection| Some((connection.binding.id, connection.keyboard_vt_keys?)))
    }

    /// Admitted keyboard-capable connections, without device identities.
    pub fn keyboard_sources(&self) -> usize {
        self.admitted_keyboards().count()
    }

    pub(crate) fn keyboard_vt_keys(&self) -> u16 {
        self.nodes.borrow().vt_keys(self.admitted_keyboards())
    }

    pub(crate) fn measure(&mut self, enabled: bool) {
        self.seat.measure(enabled);
    }

    pub(crate) fn pointer_busy(&self) -> bool {
        self.seat.busy()
    }

    pub fn stats(&self) -> Stats {
        self.seat.stats
    }

    pub fn buttons_down(&self) -> usize {
        self.seat.count(true)
    }

    pub fn keys_down(&self) -> usize {
        self.seat.count(false)
    }

    /// Keep the last validated request. A grab observes one profile from
    /// press through release; a gesture keeps its owner through cancellation.
    pub fn reload(&mut self, config: Config) -> Result<(), TrackpadError> {
        self.seat.reload(config, self.queue)?;
        self.configure();
        Ok(())
    }

    fn configure(&mut self) {
        for device in &mut self.devices {
            device.pointer.reload(&mut device.device, &self.seat);
        }
        // A report-only update during a grab must not postpone reading
        // the kernel frames that end it. Setters can queue new events.
        if self.seat.pending.is_none() {
            self.queue = Queue::Pending;
        }
    }

    /// Revoke the previous security or output context. Discard queued
    /// libinput events and unread kernel frames before accepting new input.
    /// Timestamps alone cannot identify stale events (even zero is valid).
    pub fn cancel(&mut self, mut emit: impl FnMut(Event)) {
        let time = now_us();
        for device in self.devices.drain(..) {
            self.seat.cancel(device.binding.id, time, &mut emit);
            emit(Event::DeviceLost {
                device: device.binding.id,
            });
        }
        self.seat.settle();
        self.context.suspend();
        self.stale = true;
        self.queue = Queue::Pending;
    }

    /// Call before acknowledging seat disable. No live device or Compio
    /// registration is retained; the context keeps its udev seat assignment.
    pub fn suspend(&mut self, emit: impl FnMut(Event)) {
        if self.ready.take().is_some() {
            self.cancel(emit);
        }
    }

    /// Re-arm after seat enable. Dispatch discards pre-suspend queue entries
    /// in bounded turns before resuming enumeration and applying profiles.
    pub fn resume(&mut self) -> io::Result<()> {
        if self.ready.is_none() {
            self.ready = Some(PollFd::new(self.context.as_fd().try_clone_to_owned()?)?);
        }
        Ok(())
    }
}

fn now_us() -> u64 {
    let now = clock_gettime(ClockId::Monotonic);
    now.tv_sec as u64 * 1_000_000 + now.tv_nsec as u64 / 1_000
}
