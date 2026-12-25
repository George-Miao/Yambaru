//! Single-owner libinput source for the Compio session thread.

mod devices;
mod events;
mod pad;
mod seat;
#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::rc::Rc;
use std::task::{Context, Poll};

use compio::runtime::fd::PollFd;
use input::event::{DeviceEvent, EventTrait};
use input::{Device, Event as InputEvent, Libinput};
use rustix::time::{ClockId, clock_gettime};

use devices::{Binding, Change, Nodes, Restricted};
use pad::Touchpad;
pub use pad::{Acceleration, Config, Pad, Profile, ResolutionSource};
use seat::Seat;
pub use seat::{Event, Gesture, Owner, Phase, Stats};

use crate::TrackpadError;

const BATCH: usize = 16;

struct Connection {
    binding: Binding,
    device: Device,
    pad: Option<Touchpad>,
}

/// Owns the context and the only registration for its readiness descriptor.
/// Use `poll_ready` even after a dispatch: queued work need not wake the fd.
pub struct Input {
    ready: Option<PollFd<OwnedFd>>,
    context: Libinput,
    nodes: Rc<RefCell<Nodes>>,
    devices: Vec<Connection>,
    seat: Seat,
    queued: bool,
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
            queued: true,
            stale: false,
        })
    }

    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &self.ready {
            None => Poll::Pending,
            Some(_) if self.queued => Poll::Ready(Ok(())),
            Some(fd) => fd.poll_read_ready(cx),
        }
    }

    /// Drain at most one batch. Configure additions already in the queue
    /// before letting libinput read the first motion from those devices.
    pub fn dispatch(&mut self, mut emit: impl FnMut(Event)) -> io::Result<()> {
        if self.ready.is_none() {
            return Ok(());
        }
        if !self.queued {
            self.context.dispatch()?;
        }
        for _ in 0..BATCH {
            let Some(event) = self.context.next() else {
                self.queued = false;
                if self.stale {
                    self.context
                        .resume()
                        .map_err(|()| io::Error::other("libinput resume failed"))?;
                    self.stale = false;
                    self.queued = true;
                } else {
                    self.reconcile(&mut emit);
                }
                return Ok(());
            };
            if !self.stale {
                self.process(event, &mut emit);
                self.apply_deferred();
            }
        }
        // The fd is no longer necessarily readable. One extra turn when
        // exactly BATCH events arrived is cheaper than peeking past the cap.
        self.queued = true;
        Ok(())
    }

    fn reconcile(&mut self, emit: &mut impl FnMut(Event)) {
        // A restricted close can mean temporary suspension. Only reconcile
        // once every event in this dispatch has reached its queue position.
        let mut nodes = self.nodes.borrow_mut();
        if !nodes.changed {
            return;
        }
        for connection in &mut self.devices {
            let Some(change) = connection
                .binding
                .reconcile(&nodes, connection.device.sysname())
            else {
                continue;
            };
            self.seat.cancel(connection.binding.id, now_us(), emit);
            if let (Change::Resumed(hardware), Some(pad)) = (change, &mut connection.pad) {
                pad.resume(&mut connection.device, hardware, &self.seat.requested);
                self.queued = true;
            }
        }
        nodes.finish();
        drop(nodes);
        self.apply_deferred();
    }

    fn process(&mut self, event: InputEvent, emit: &mut impl FnMut(Event)) {
        let mut device = event.device();
        if matches!(event, InputEvent::Device(DeviceEvent::Added(_))) {
            let bound = self.nodes.borrow_mut().bind(device.sysname());
            if let Some((binding, hardware)) = bound {
                self.devices.push(Connection {
                    pad: Touchpad::add(&mut device, binding.id, hardware, &self.seat.requested),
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
            self.seat
                .cancel(self.devices.swap_remove(index).binding.id, now_us(), emit);
        } else if let Some(event) =
            self.devices[index].translate(&mut self.seat, event, &self.nodes)
        {
            emit(event);
        }
    }

    pub fn pads(&self) -> impl Iterator<Item = &Pad> {
        self.devices
            .iter()
            .filter_map(|device| device.pad.as_ref().map(|pad| &pad.status))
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
        self.seat.reload(config)?;
        self.configure();
        Ok(())
    }

    fn configure(&mut self) {
        for device in &mut self.devices {
            if let Some(pad) = &mut device.pad {
                pad.reload(&mut device.device, &self.seat.requested, self.seat.deferred);
            }
        }
        self.queued = true;
    }

    fn apply_deferred(&mut self) {
        if self.seat.settle() {
            self.configure();
        }
    }

    /// Revoke the previous security or output context. Discard queued
    /// libinput events and unread kernel frames before accepting new input.
    /// Timestamps alone cannot identify stale events (even zero is valid).
    pub fn cancel(&mut self, mut emit: impl FnMut(Event)) {
        let time = now_us();
        for device in self.devices.drain(..) {
            self.seat.cancel(device.binding.id, time, &mut emit);
        }
        self.seat.settle();
        self.context.suspend();
        self.stale = true;
        self.queued = true;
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
