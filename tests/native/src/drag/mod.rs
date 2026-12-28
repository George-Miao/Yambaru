use std::fs::File;
use std::io;
use std::time::{Duration, Instant};

use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_data_source::WlDataSource;
use wayland_client::{EventQueue, WEnum};
use yambaru_harness::XdgClient;

use self::source::Source;
use self::transfer::{MIME, Transfer};
use self::wire::{Inbox, Message};
use crate::gesture::Gesture;
use crate::input::{Batch, Input};
use crate::trace::{Client, Event, Trace};

mod source;
mod transfer;
mod wire;

pub struct Drag {
    queue: EventQueue<Inbox>,
    inbox: Inbox,
    manager: WlDataDeviceManager,
    device: WlDataDevice,
    source: Source<WlDataSource>,
    target: Target,
}

impl Drag {
    pub fn bind(
        client: Client,
        xdg: &mut XdgClient,
        input: &mut Input,
        gestures: bool,
        trace: &mut Trace,
    ) -> io::Result<(Self, Batch)> {
        let mut queue = xdg.connection().new_event_queue();
        let qh = queue.handle();
        xdg.connection().display().get_registry(&qh, gestures);
        let batch = input.handle(xdg.roundtrip()?, trace)?;
        let mut inbox = Inbox::default();
        queue
            .dispatch_pending(&mut inbox)
            .map_err(io::Error::other)?;
        let manager = inbox
            .manager
            .take()
            .ok_or_else(|| io::Error::other("missing wl_data_device_manager v3"))?;
        let seat = xdg
            .seat()
            .ok_or_else(|| io::Error::other("missing wl_seat"))?;
        let device = manager.get_data_device(seat, &qh, ());
        if gestures {
            let gestures = inbox
                .gestures
                .take()
                .ok_or_else(|| io::Error::other("missing zwp_pointer_gestures_v1"))?;
            let pointer = xdg
                .pointer()
                .ok_or_else(|| io::Error::other("missing wl_pointer"))?;
            gestures.get_swipe_gesture(pointer, &qh, ());
            gestures.get_pinch_gesture(pointer, &qh, ());
        }
        let target = Target {
            client,
            mime: None,
            hover: None,
            copy: false,
            transfer: None,
        };
        Ok((
            Self {
                queue,
                inbox,
                manager,
                device,
                source: Source::Idle,
                target,
            },
            batch,
        ))
    }

    pub fn start(&mut self, xdg: &XdgClient, serial: u32, stale: bool) -> io::Result<()> {
        self.idle()?;
        let source = self.manager.create_data_source(&self.queue.handle(), ());
        source.offer(MIME.into());
        source.set_actions(DndAction::Copy);
        self.device
            .start_drag(Some(&source), xdg.surface(), None, serial);
        self.source = Source::Active {
            source,
            deadline: (!stale).then(|| Instant::now() + Duration::from_secs(20)),
        };
        self.queue.flush().map_err(io::Error::other)
    }

    pub fn deadline(&self) -> Option<Instant> {
        match self.source {
            Source::Active { deadline, .. } => deadline,
            _ => None,
        }
    }

    pub fn reader(&self) -> Option<&File> {
        self.target.transfer.as_ref().map(|transfer| &transfer.pipe)
    }

    pub fn idle(&mut self) -> io::Result<()> {
        if self.deadline().is_some()
            || self.target.transfer.is_some()
            || self.target.hover.is_some()
        {
            return Err(io::Error::other("unfinished drag"));
        }
        // The compositor may silently ignore a stale serial. Retire that unused
        // source only after the guest has had a chance to observe rejection.
        if let Source::Active { source, .. } = &self.source {
            source.destroy();
            self.source = Source::Idle;
        }
        Ok(())
    }

    pub fn dispatch(&mut self, xdg: &XdgClient, trace: &mut Trace) -> io::Result<()> {
        self.queue
            .dispatch_pending(&mut self.inbox)
            .map_err(io::Error::other)?;
        for message in self.inbox.events.drain(..) {
            match message {
                Message::Swipe(event) => trace.emit(
                    self.target.client,
                    Event::Gesture(Gesture::swipe(xdg.surface(), event)?),
                )?,
                Message::Pinch(event) => trace.emit(
                    self.target.client,
                    Event::Gesture(Gesture::pinch(xdg.surface(), event)?),
                )?,
                Message::Device(event) => self.target.device(xdg, event, trace)?,
                Message::Offer(offer, event) => self.target.offer(offer, event, trace)?,
                Message::Source(source, event) => {
                    if let Some(record) = self.source.handle(&source, event)? {
                        if matches!(record, Event::Finished | Event::Cancelled) {
                            source.destroy();
                        }
                        trace.emit(Client::A, record)?;
                    }
                }
            }
        }
        if let Some(transfer) = &mut self.target.transfer
            && let Some(uri) = transfer.receive()?
        {
            trace.emit(Client::B, Event::Payload { uri })?;
            transfer.offer.finish();
            transfer.offer.destroy();
            self.target.transfer = None;
        }
        self.queue.flush().map_err(io::Error::other)
    }
}

struct Target {
    client: Client,
    mime: Option<WlDataOffer>,
    hover: Option<WlDataOffer>,
    copy: bool,
    transfer: Option<Transfer>,
}

impl Target {
    fn offer(
        &mut self,
        offer: WlDataOffer,
        event: wl_data_offer::Event,
        trace: &mut Trace,
    ) -> io::Result<()> {
        match event {
            wl_data_offer::Event::Offer { mime_type } if mime_type == MIME => {
                self.mime = Some(offer)
            }
            wl_data_offer::Event::Action { dnd_action } if self.hover.as_ref() == Some(&offer) => {
                self.copy = dnd_action == WEnum::Value(DndAction::Copy);
                if self.copy && self.client == Client::B {
                    trace.emit(self.client, Event::Accepted)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn device(
        &mut self,
        xdg: &XdgClient,
        event: wl_data_device::Event,
        trace: &mut Trace,
    ) -> io::Result<()> {
        let record = match event {
            wl_data_device::Event::Selection { id: Some(id) } => {
                id.destroy();
                return Ok(());
            }
            wl_data_device::Event::Enter {
                serial,
                surface,
                x,
                y,
                id,
            } => {
                let offer = id.ok_or_else(|| io::Error::other("missing drag offer"))?;
                if surface != *xdg.surface() || self.mime.take().as_ref() != Some(&offer) {
                    return Err(io::Error::other("wrong drag target or MIME type"));
                }
                if self.client == Client::B {
                    offer.accept(serial, Some(MIME.into()));
                    offer.set_actions(DndAction::Copy, DndAction::Copy);
                } else {
                    offer.accept(serial, None);
                }
                self.hover = Some(offer);
                self.copy = false;
                xdg.connection().flush().map_err(io::Error::other)?;
                Event::DragEnter { x, y }
            }
            wl_data_device::Event::Motion { x, y, time } => Event::DragMotion { x, y, time },
            wl_data_device::Event::Leave => {
                if let Some(offer) = self.hover.take() {
                    offer.destroy();
                }
                Event::DragLeave
            }
            wl_data_device::Event::Drop => {
                trace.emit(self.client, Event::Drop)?;
                if self.client != Client::B || !self.copy || self.transfer.is_some() {
                    return Err(io::Error::other("drop without an accepted B offer"));
                }
                let offer = self
                    .hover
                    .take()
                    .ok_or_else(|| io::Error::other("drop without enter"))?;
                self.transfer = Some(Transfer::request(offer)?);
                return Ok(());
            }
            _ => return Ok(()),
        };
        trace.emit(self.client, record)
    }
}
