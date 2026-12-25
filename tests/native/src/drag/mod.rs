use std::fs::File;
use std::io;
use std::time::{Duration, Instant};

use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use wayland_client::{EventQueue, WEnum};
use yambaru_harness::XdgClient;

use self::transfer::{MIME, Transfer, send};
use self::wire::{Inbox, Message};
use crate::input::{Batch, Input};
use crate::trace::{Client, Event, Trace};

mod transfer;
mod wire;

pub struct Drag {
    queue: EventQueue<Inbox>,
    inbox: Inbox,
    manager: WlDataDeviceManager,
    device: WlDataDevice,
    source: Option<WlDataSource>,
    deadline: Option<Instant>,
    target: Target,
}

impl Drag {
    pub fn bind(
        client: Client,
        xdg: &mut XdgClient,
        input: &mut Input,
        trace: &mut Trace,
    ) -> io::Result<(Self, Batch)> {
        let mut queue = xdg.connection().new_event_queue();
        let qh = queue.handle();
        xdg.connection().display().get_registry(&qh, ());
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
                source: None,
                deadline: None,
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
        self.source = Some(source);
        if !stale {
            self.deadline = Some(Instant::now() + Duration::from_secs(20));
        }
        self.queue.flush().map_err(io::Error::other)
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    pub fn reader(&self) -> Option<&File> {
        self.target.transfer.as_ref().map(|transfer| &transfer.pipe)
    }

    pub fn idle(&mut self) -> io::Result<()> {
        if self.deadline.is_some() || self.target.transfer.is_some() || self.target.hover.is_some()
        {
            return Err(io::Error::other("unfinished drag"));
        }
        // The compositor may silently ignore a stale serial. Retire that unused
        // source only after the guest has had a chance to observe rejection.
        if let Some(stale) = self.source.take() {
            stale.destroy();
        }
        Ok(())
    }

    pub fn dispatch(&mut self, xdg: &XdgClient, trace: &mut Trace) -> io::Result<()> {
        self.queue
            .dispatch_pending(&mut self.inbox)
            .map_err(io::Error::other)?;
        for message in self.inbox.events.drain(..) {
            match message {
                Message::Device(event) => self.target.device(xdg, event, trace)?,
                Message::Offer(offer, event) => self.target.offer(offer, event, trace)?,
                Message::Source(source, event) => {
                    if self.source.as_ref() != Some(&source) {
                        return Err(io::Error::other("event for inactive data source"));
                    }
                    let record = match event {
                        wl_data_source::Event::Send { mime_type, fd } => {
                            send(&mime_type, fd)?;
                            Event::Sent
                        }
                        wl_data_source::Event::DndDropPerformed => Event::DropPerformed,
                        wl_data_source::Event::DndFinished | wl_data_source::Event::Cancelled => {
                            source.destroy();
                            self.source = None;
                            self.deadline = None;
                            if matches!(event, wl_data_source::Event::Cancelled) {
                                Event::Cancelled
                            } else {
                                Event::Finished
                            }
                        }
                        _ => continue,
                    };
                    trace.emit(Client::A, record)?;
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
